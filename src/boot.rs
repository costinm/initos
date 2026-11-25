//! PID 1 boot sequence and initrd image handling.
//!
//! Keep docs/boot_sequence.md in sync with this module when changing boot
//! environment variables, paths, mount order, or switch-root behavior.

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

const DEV_TPM_PREFIX: &[u8] = b"devc:";
const SECURE_TPM_PREFIX: &[u8] = b"secc:";

#[path = "boot_log.rs"]
mod boot_log;

// Mirror boot diagnostics, not authentication input or distro child output.
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        std::eprintln!($($arg)*);
        $crate::boot::boot_log::record(format_args!($($arg)*));
    }};
}

#[path = "root_menu.rs"]
mod root_menu;
#[path = "boot_mesh.rs"]
mod boot_mesh;
#[path = "boot_handoff.rs"]
mod boot_handoff;

/// Firmware's detected partition is authoritative; STATE paths are not.
fn publish_next_slot(state: &Path, partition: Option<u32>) -> io::Result<()> {
    let base = state.join("initos");
    let (current, next) = match partition {
        Some(101) => ("101", "102"),
        Some(102) => ("102", "101"),
        _ => return Ok(()),
    };
    for (name, value) in [(".current", current), (".next", next)] {
        let destination = base.join(name);
        if fs::symlink_metadata(&destination).is_ok_and(|metadata| metadata.is_file())
            && fs::read(&destination).ok().as_deref() == Some(value.as_bytes())
        {
            continue;
        }
        let temporary = base.join(format!("{}.boot", name));
        match fs::remove_file(&temporary) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?
            .write_all(value.as_bytes())?;
        fs::rename(temporary, destination)?;
    }
    if fs::read_link(base.join("next")).ok().as_deref() == Some(Path::new(next)) {
        return Ok(());
    }
    let temporary = base.join(".next-boot");
    // Never remove a directory or recursively clean STATE.
    match fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::os::unix::fs::symlink(next, &temporary)?;
    fs::rename(&temporary, base.join("next"))
}

// Update hints must never make an otherwise bootable root unavailable.
fn publish_next_slot_best_effort(state: &Path, partition: Option<u32>) {
    if let Err(e) = publish_next_slot(state, partition) {
        eprintln!("initos: {}", e);
    }
}

fn allow_dev_fallback(verified_boot: Option<bool>) -> bool {
    matches!(verified_boot, Some(false))
}

fn skip_state_provision(c_exists: bool, stateless: bool, test_provision: bool) -> bool {
    !c_exists && stateless && !test_provision
}

fn require_state_encrypt(
    features: Option<crate::mount::StateFeatures>,
    stateless_skip: bool,
) -> Result<(), &'static str> {
    if features.is_some_and(|features| !features.encrypt) && !stateless_skip {
        return Err("STATE lacks ext4 encrypt feature; enable it offline before provisioning c");
    }
    Ok(())
}

fn unlock_or_recover(
    tpm: Option<Result<(), Box<dyn std::error::Error>>>,
    recover: impl FnOnce() -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    match tpm {
        Some(Ok(())) => Ok(()),
        result => {
            if let Some(Err(e)) = result {
                eprintln!("initos: TPM /c unlock failed: {}", e);
            }
            recover()
        }
    }
}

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
/// store is provisioned and signed at staging time (setup-deb /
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
    boot_log::enable();
    // None  = EFI SecureBoot state could not be read (hard fail, no dev fallback)
    // Some(false) = SecureBoot explicitly disabled (dev initrd fallback applies)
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
        crate::mount::mount_filesystem(dev.to_str().unwrap(), state_mount, "ext4", false)?;
        if let Err(e) = boot_log::mounted_state() {
            eprintln!("initos: cannot pin mounted STATE for failure diagnostics: {e}");
        }
        eprintln!("initos: mounted data device at {}", state_mount);
        publish_next_slot_best_effort(Path::new(state_mount), boot_partition_id);
        // Copy-installed CAS objects need preparation before the first
        // verity=require mount, not a later OS oneshot.
        // A failed auxiliary-store preparation warns; mounts still enforce
        // verity=require and retain their existing critical/noncritical policy.
        let objects = boot_objects(state_mount);
        if let Err(e) = prepare_boot_store(&objects) {
            eprintln!("initos: boot store preparation failed (continuing): {}", e);
        }
        require_state_encrypt(
            features,
            skip_state_provision(
                Path::new(state_mount).join("c").exists(),
                env::var("INITOS_STATELESS").as_deref() == Ok("1"),
                env::var("INITOS_TEST_PROVISION").as_deref() == Ok("1"),
            ),
        )?;
        if let Err(error) = unlock_state_c(state_mount, verified_boot) {
            if !verified_boot {
                return Err(error);
            }
            // Only a published recovery ciphertext admits the age-only rescue
            // console. Fresh provisioning never published one, so the console
            // could never authenticate; the only path is a reboot that retries
            // provisioning from this same signed, verified initrd. Never an
            // unauthenticated shell.
            if locked_state_rescue_possible(state_mount) {
                eprintln!(
                    "initos: STATE unlock failed: {}; attempting verified locked-state rescue",
                    error
                );
                // Only this failure admits rescue. Never turn a later signature
                // failure into execution of the image that failed verification.
                return boot_locked_state_rescue(state_mount, boot_partition_id);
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
            enable_store_verity(&objects)?;
            eprintln!("initos: QEMU test fixture CAS provisioned before mount");
        }

        let root_mount = "/sysroot";
        // Password recovery/provisioning has finished; never consume its input.
        let explicit_root = env::var("INITOS_ROOT").ok();
        let selected_root = root_menu::select(
            &Path::new(state_mount).join("c/roots"),
            boot_partition_id,
            explicit_root.clone(),
        );
        if selected_root == Some(root_menu::Selection::Mesh) {
            return boot_signed_sidecar(state_mount, boot_partition_id, false);
        }
        if selected_root == Some(root_menu::Selection::Recovery) {
            return boot_signed_sidecar(state_mount, boot_partition_id, true);
        }
        let selected_root = match selected_root {
            Some(root_menu::Selection::Root(name)) => Some(name),
            _ => None,
        };
        let root_image = mount_rootfs(
            state_mount,
            root_mount,
            &img,
            verified_boot,
            boot_partition_id,
            selected_root.as_deref(),
            explicit_root.is_some(),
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
        let signed_sidecar_mounted = match mount_sidecar(
            state_mount,
            root_mount,
            root_image.as_deref(),
            verified_boot,
            boot_partition_id,
        ) {
            Ok(verified) => verified,
            Err(e) => {
                eprintln!("initos: boot sidecar not available (continuing): {}", e);
                false
            }
        };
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
        if let Err(e) =
            bind_encrypted_state_paths(state_mount, root_mount)
        {
            eprintln!("initos: state path binds incomplete (continuing): {}", e);
        }
        mount_system_filesystems(root_mount).map_err(|e| format!("system filesystems: {}", e))?;
        if let Err(e) = boot_handoff::shared_nix_links(Path::new(root_mount)) {
            eprintln!("initos: shared Nix runtime links incomplete (continuing): {e}");
        }

        let init = select_init(state_mount, root_mount, boot_partition_id)?;
        if init.systemd {
            boot_handoff::prepare_environment(Path::new(root_mount))?;
            if let Err(e) = boot_handoff::link_mesh_unit(Path::new(root_mount), signed_sidecar_mounted) {
                eprintln!("initos: optional mesh unit not linked: {e}; read-only roots must prepackage unit links");
            }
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
            let dev_init_path = "/opt/busybox/bin/sh";
            let boot_error = e.to_string().replace('\0', "\\0");
            env::set_var("INITOS_BOOT_ERROR", &boot_error);
            eprintln!(
                "initos: executing insecure emergency shell: {} error={}",
                dev_init_path, boot_error
            );
            let init_c = std::ffi::CString::new(dev_init_path).unwrap();
            let interactive = std::ffi::CString::new("-i").unwrap();
            let argv = [init_c.as_ptr(), interactive.as_ptr(), std::ptr::null()];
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
fn boot_locked_state_rescue(
    state_mount: &str,
    boot_partition_id: Option<u32>,
) -> Result<(), Box<dyn std::error::Error>> {
    boot_signed_sidecar(state_mount, boot_partition_id, true)
}

fn boot_signed_sidecar(
    state_mount: &str,
    boot_partition_id: Option<u32>,
    recovery: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    boot_signed_sidecar_at(state_mount, boot_partition_id, recovery, "/sysroot")
}

fn boot_signed_sidecar_at(
    state_mount: &str,
    boot_partition_id: Option<u32>,
    recovery: bool,
    root: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let image = find_host_image(state_mount, "initos.erofs", boot_partition_id, true)?
        .ok_or("no signed sidecar available for recovery or mesh boot")?;
    let image = image.to_str().ok_or("invalid sidecar path")?;
    verify_image_trusted(image, "", true)?;
    crate::mount::mount_loop(image, root)?;
    crate::mount::bind_mount(state_mount, &format!("{root}/z"))?;
    mount_system_filesystems(root)?;
    // Recovery never depends on persistent home, even when STATE unlocked.
    if recovery || !c_is_unlocked(&Path::new(state_mount).join("c")) {
        mount_fs_in_root(root, "tmpfs", "home", "tmpfs")?;
    }
    if !recovery {
        // The signed rescue image is read-only and may not provide /root or
        // /nix mountpoints. These conveniences must not prevent mesh PID 1.
        bind_encrypted_state_paths(state_mount, root)?;
    }
    // Recovery networking needs the same verified kernel modules and firmware
    // as a normal boot. The boot CAS must be prepared before any
    // verity=require mount; the same active-slot and signature gates apply.
    if let Err(e) = prepare_boot_store(&boot_objects(state_mount)) {
        eprintln!("initos: boot store preparation failed (continuing): {}", e);
    }
    if let Err(e) = mount_host_images(state_mount, root, true, boot_partition_id) {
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
    eprintln!("initos: switching root to {root} init={init} args=[]");
    crate::mount::switch_root_with_args(root, init, &[])?;
    Ok(())
}

/// Locked-STATE routing: only a published recovery ciphertext admits the
/// age-only rescue console. A missing one means fresh provisioning never
/// completed; the console would loop on a nonexistent file forever, so the
/// boot fails with setup-missing guidance instead and the next verified
/// boot retries provisioning.
fn locked_state_rescue_possible(state_mount: &str) -> bool {
    Path::new(state_mount).join("initos/c.age").exists()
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
    // Kept for call-site compatibility: the root menu is now authoritative
    // and no separate explicit-root registration path exists.
    _explicit_root: bool,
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
        recursive_bind_mount(encrypted_root_str, root_mount)?;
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

/// Requires writable mounted STATE and root for fs-verity ioctls. Installer
/// copies invalidate the marker before mutation; only a complete validated walk
/// writes it. A missing marker retries after interruption, including upgrades.
fn prepare_boot_store(objects: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !objects.is_dir() {
        return Ok(());
    }
    let marker = objects
        .parent()
        .ok_or("object store has no parent")?
        .join(".verity-ready");
    if marker.is_file() {
        return Ok(());
    }
    enable_store_verity(objects)?;
    fs::write(marker, b"1\n")?;
    Ok(())
}

#[cfg(test)]
mod boot_store_preparation_tests {
    use super::prepare_boot_store;
    use std::fs;

    #[test]
    fn marker_is_written_only_after_success_and_invalidated_for_retry() {
        let temp = tempfile::tempdir().unwrap();
        let objects = temp.path().join("objects");
        let marker = temp.path().join(".verity-ready");
        fs::create_dir(&objects).unwrap();
        fs::write(objects.join("invalid"), b"not a digest object").unwrap();
        assert!(prepare_boot_store(&objects).is_err());
        assert!(!marker.exists());
        fs::remove_file(objects.join("invalid")).unwrap();
        prepare_boot_store(&objects).unwrap();
        assert_eq!(fs::read(&marker).unwrap(), b"1\n");
        // A completed store is a no-op, until installation invalidates it.
        fs::write(objects.join("invalid"), b"new unprepared content").unwrap();
        prepare_boot_store(&objects).unwrap();
        fs::remove_file(&marker).unwrap();
        assert!(prepare_boot_store(&objects).is_err());
        assert!(!marker.exists());
    }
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
    // The boot CAS was prepared before root selection (or by import).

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
) -> Result<bool, Box<dyn std::error::Error>> {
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
            return Ok(false);
        }
    };
    let sidecar_str = sidecar
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", sidecar.display()))?;
    verify_image_trusted(sidecar_str, "", verified_boot)?;
    if root_image == Some(sidecar.as_path()) {
        // The root IS the sidecar image; it is already mounted whole.
        return Ok(false);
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
    crate::mount::mount_loop(sidecar_str, target_str)?;
    eprintln!(
        "initos: mounted boot sidecar {} at {}",
        sidecar.display(),
        target_str
    );
    // /opt enrichment is optional and can fail on a read-only distro. That
    // must not discard proof that the signed /mnt/initos mount succeeded.
    if let Err(e) = bind_sidecar_opt(root_mount, &target) {
        eprintln!("initos: sidecar /opt binds incomplete (continuing): {e}");
    }
    Ok(verified_boot)
}

fn bind_sidecar_opt(root_mount: &str, target: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if Path::new(root_mount).join("nix/store").is_dir() {
        eprintln!(
            "initos: nix store in root - /opt is activation-owned, sidecar exposed at /mnt/initos only"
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
        .chain(std::iter::once("c/home/system/etc/init"))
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

fn unlock_state_c(
    state_mount: &str,
    verified_boot: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let c_dir = Path::new(state_mount).join("c");
    // Explicit signed stateless configurations retain their no-STATE behavior.
    // Never use this option to bypass a pre-existing encrypted host.
    if skip_state_provision(
        c_dir.exists(),
        env::var("INITOS_STATELESS").as_deref() == Ok("1"),
        env::var("INITOS_TEST_PROVISION").as_deref() == Ok("1"),
    ) {
        return Ok(());
    }
    if !c_dir.exists()
        || crate::fscrypt::policy_identifier(c_dir.to_str().ok_or("invalid STATE path")?)?.is_none()
    {
        return crate::state::init_c(Path::new(state_mount), verified_boot);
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
    let tpm = Path::new("/dev/tpmrm0")
        .exists()
        .then(|| unlock_c_with_tpm(&c_dir, verified_boot));
    unlock_or_recover(tpm, || {
        unlock_c_with_password(&c_dir, &c_age, verified_boot)
    })
}

fn c_is_unlocked(c_dir: &Path) -> bool {
    c_dir.join("home").is_dir()
}

/// TPM unlock path. PCR 7 is extended only on this successful-unseal path:
/// a failed unseal leaves PCR 7 unchanged, and the password/reseal path
/// never extends (recovery is not a TPM unseal). Testable: unseal, unlock
/// and extend are injected in unit tests, never mocked against real STATE.
fn unlock_c_with_tpm_seams(
    c_dir: &Path,
    unseal: &mut dyn FnMut() -> Result<Vec<u8>, Box<dyn std::error::Error>>,
    unlock: &mut dyn FnMut(&[u8]) -> Result<(), Box<dyn std::error::Error>>,
    extend: &mut dyn FnMut() -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let fscrypt_key = unseal()?;
    unlock(&fscrypt_key)?;
    if !c_is_unlocked(c_dir) {
        return Err(format!("{} did not unlock with TPM", c_dir.display()).into());
    }
    eprintln!("initos: unlocked {} using TPM", c_dir.display());

    // Anti-replay: extend PCR 7 so the sealed secret cannot be unsealed again
    // in this boot session. Errors are non-fatal — the secret is already in
    // the fscrypt keyring and a failed extend only means a second unseal might
    // still succeed this boot.
    match extend() {
        Ok(()) => eprintln!("initos: PCR 7 extended (sealed against further unseal)"),
        Err(e) => eprintln!("initos: PCR 7 extend failed (non-fatal): {}", e),
    }

    Ok(())
}

fn unlock_c_with_tpm(c_dir: &Path, verified_boot: bool) -> Result<(), Box<dyn std::error::Error>> {
    unlock_c_with_tpm_seams(
        c_dir,
        &mut || unseal_key(verified_boot),
        &mut |key| crate::state::unlock_existing(c_dir, key),
        &mut || {
            let mut dev = crate::tpm2::open()?;
            crate::tpm2::pcr_extend(&mut dev, 7)
        },
    )
}

/// One password attempt. Unlock failure retries; a reseal failure after the
/// filesystem actually unlocked is only a warning — the host stays unlocked,
/// no password retry happens, and the locked-state rescue is never entered.
/// Testable: `unlock` and `reseal` are injected in unit tests. The key is
/// never logged.
fn unlock_attempt(
    c_dir: &Path,
    c_age: &Path,
    pass: &str,
    unlock: &mut dyn FnMut(&[u8]) -> Result<(), Box<dyn std::error::Error>>,
    reseal: &mut dyn FnMut(&[u8]) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let key = if c_age.exists() {
        decrypt_age_with_key_file(c_age, pass.as_bytes())?
    } else {
        pass.bytes().collect()
    };
    unlock(&key)?;
    if !c_is_unlocked(c_dir) {
        return Err(format!("{} did not unlock", c_dir.display()).into());
    }
    match reseal(&key) {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!(
                "initos: warning: post-unlock TPM reseal failed (continuing; STATE remains unlocked and the recovery password still works): {}",
                e
            );
            Ok(())
        }
    }
}

/// Total console budget for boot-time password recovery, shared across all
/// attempts. It starts after the TPM unseal fails or the TPM is absent, so
/// silence or partial input can never block an unattended boot: at expiry
/// the read fails with a distinct timeout and the boot continues to the
/// verified local recovery. Its console login and explicit CLI provisioning
/// stay interactive by design; recovery is independent of mesh networking.
const BOOT_PASSWORD_BUDGET_SECS: u64 = 30;

fn boot_password_budget() -> Duration {
    // Fixture-only override (short timeouts in tests): honored exclusively
    // under the signed-cmdline INITOS_TEST_MODE, never for production boots.
    if env::var("INITOS_TEST_MODE").as_deref() == Ok("1") {
        if let Ok(secs) = env::var("INITOS_TEST_PASSWORD_BUDGET_SECS").as_deref().unwrap_or("").parse::<u64>() {
            return Duration::from_secs(secs);
        }
    }
    Duration::from_secs(BOOT_PASSWORD_BUDGET_SECS)
}

fn unlock_c_with_password(
    c_dir: &Path,
    c_age: &Path,
    verified_boot: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    // One aggregate deadline: every attempt shares the same budget, so fast
    // wrong attempts can still finish before it. Reading the actual console
    // (not journal-piped stdio) keeps password entry reachable after PID 1
    // stdio changes, and the bounded read never leaks a blocked reader.
    let deadline = Instant::now() + boot_password_budget();
    let mut read =
        |prompt: &str| crate::cmd::read_secret_until(prompt, Some(deadline), true);
    let mut unlock = |key: &[u8]| crate::state::unlock_existing(c_dir, key);
    let mut reseal = |key: &[u8]| crate::state::seal_after_recovery(key, verified_boot);
    unlock_c_with_password_seams(
        c_dir,
        c_age,
        verified_boot,
        &mut read,
        &mut unlock,
        &mut reseal,
    )
}

fn unlock_c_with_password_seams(
    c_dir: &Path,
    c_age: &Path,
    verified_boot: bool,
    read: &mut dyn FnMut(&str) -> Result<String, Box<dyn std::error::Error>>,
    unlock: &mut dyn FnMut(&[u8]) -> Result<(), Box<dyn std::error::Error>>,
    reseal: &mut dyn FnMut(&[u8]) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    for attempt in 1..=3 {
        let prompt = if c_age.exists() {
            "Enter host unlock password: "
        } else {
            "Enter crypt password: "
        };
        let pass = match read(prompt) {
            Ok(pass) => pass,
            Err(e) => {
                if e.downcast_ref::<crate::cmd::SecretTimeout>().is_some() {
                    // Distinct, non-secret timeout: the budget is exhausted
                    // and boot continues to the verified rescue instead of
                    // waiting for a console that nobody is using.
                    return Err(format!(
                        "boot password recovery budget expired after {}s total: {}",
                        boot_password_budget().as_secs(),
                        e
                    )
                    .into());
                }
                return Err(e);
            }
        };
        if pass.is_empty() {
            continue;
        }

        match unlock_attempt(c_dir, c_age, &pass, unlock, reseal) {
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

pub(crate) fn decrypt_age_with_key_file(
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
    // enabled and digest-validated by import tools or first-boot preparation.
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
    for (source, target) in [
        (Path::new(state_mount).join("c/home"), Path::new(root_mount).join("home")),
        (Path::new(state_mount).join("c/home/root"), Path::new(root_mount).join("root")),
        (Path::new(state_mount).join("c/nix"), Path::new(root_mount).join("nix")),
    ] {
        optional_bind(&source, &target, bind_if_both_dirs_exist);
    }
    // The store bind above replaces the root's whole /nix with the shared
    // host tree (STATE c/nix), including /nix/var/nix/profiles. Init selection
    // never consults that shared profile: each root supplies /sbin/init or a
    // conventional systemd path, unless an operator override owns handoff.
    Ok(())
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
        // success rather than aborting mesh preparation after the failed bind.
        fs::write(root.join("root"), b"not a mountpoint").unwrap();
        assert!(bind_encrypted_state_paths(state.to_str().unwrap(), root.to_str().unwrap()).is_ok());
        let mut attempted = false;
        assert!(optional_bind(&state, &root, |_, _| { attempted = true; Ok(()) }));
        assert!(attempted);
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
    if !target.is_dir() {
        // Conventional roots are writable at this point, so a missing
        // mountpoint is created rather than silently skipped: a staged NixOS
        // root must get /nix (shared store bind) or its /sbin/init store
        // path cannot exec. On a read-only root the creation fails and the
        // bind is reported as an actionable provider bug instead of a quiet
        // skip that would leave /nix or /z absent after handoff.
        if let Err(e) = fs::create_dir(target) {
            return Err(format!(
                "bind target {} missing and could not be created ({}): the root must provide this mountpoint (a manually installed NixOS root carries nix/ and z/ - docs/usage-nix.md)",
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
    fn missing_next_slot_is_nonfatal() {
        let dir = tempdir().unwrap();
        publish_next_slot(dir.path(), None).unwrap();
        publish_next_slot(dir.path(), Some(103)).unwrap();
        assert!(!dir.path().join("initos").exists());
        publish_next_slot_best_effort(dir.path(), Some(101));
        let next = dir.path().join("initos/next");
        fs::create_dir_all(&next).unwrap();
        publish_next_slot_best_effort(dir.path(), Some(102));
        assert!(next.is_dir());
    }

    #[test]
    fn next_slot_tracks_firmware_partition_and_unchanged_is_noop() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempdir().unwrap();
        let base = dir.path().join("initos");
        fs::create_dir(&base).unwrap();
        for (active, next) in [(101, "102"), (102, "101")] {
            publish_next_slot(dir.path(), Some(active)).unwrap();
            assert_eq!(
                fs::read_to_string(base.join(".current")).unwrap(),
                active.to_string()
            );
            assert_eq!(fs::read_to_string(base.join(".next")).unwrap(), next);
            assert_eq!(fs::read_link(base.join("next")).unwrap(), Path::new(next));
            for name in [".current", ".next", "next"] {
                let before = fs::symlink_metadata(base.join(name)).unwrap();
                for partition in [Some(active), None, Some(0), Some(103)] {
                    publish_next_slot(dir.path(), partition).unwrap();
                }
                let after = fs::symlink_metadata(base.join(name)).unwrap();
                assert_eq!(before.ino(), after.ino());
                assert_eq!(before.modified().unwrap(), after.modified().unwrap());
            }
        }
        fs::remove_file(base.join("next")).unwrap();
        fs::create_dir(base.join("next")).unwrap();
        assert!(publish_next_slot(dir.path(), Some(101)).is_err());
        assert!(base.join("next").is_dir());
    }

    #[test]
    fn recovery_and_development_fallback_matrix() {
        use std::cell::Cell;
        for secure in [false, true] {
            for tpm_ok in [false, true] {
                for password_ok in [false, true] {
                    let prompted = Cell::new(false);
                    let tpm = if tpm_ok {
                        Ok(())
                    } else {
                        Err("TPM failure".into())
                    };
                    let result = unlock_or_recover(Some(tpm), || {
                        prompted.set(true);
                        if password_ok {
                            Ok(())
                        } else {
                            Err("password failure".into())
                        }
                    });
                    assert_eq!(prompted.get(), !tpm_ok);
                    assert_eq!(result.is_ok(), tpm_ok || password_ok);
                    if result.is_err() {
                        assert_eq!(allow_dev_fallback(Some(secure)), !secure);
                    }
                }
            }
            // Non-STATE failures obey exactly the same verified-mode decision.
            assert_eq!(allow_dev_fallback(Some(secure)), !secure);
        }
        assert!(!allow_dev_fallback(None));
    }

    #[test]
    fn stateless_skip_never_bypasses_existing_or_explicit_provision() {
        for c_exists in [false, true] {
            for stateless in [false, true] {
                for provision in [false, true] {
                    assert_eq!(
                        skip_state_provision(c_exists, stateless, provision),
                        !c_exists && stateless && !provision
                    );
                }
            }
        }
    }

    #[test]
    fn missing_encrypt_feature_stops_before_policy_or_password_provisioning() {
        use std::cell::Cell;
        let provisioned = Cell::new(false);
        let features = crate::mount::StateFeatures {
            encrypt: false,
            verity: false,
        };
        let result = require_state_encrypt(Some(features), false).map(|()| provisioned.set(true));
        assert!(result.is_err());
        assert!(!provisioned.get());
        assert!(require_state_encrypt(Some(features), true).is_ok());
        assert!(require_state_encrypt(
            Some(crate::mount::StateFeatures {
                encrypt: true,
                verity: false
            }),
            false
        )
        .is_ok());
    }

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
    fn select_init_slot_override_matches_boot_partition_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        let current = dir.path().join("c/home/system/etc/init");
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
        for slot in [101, 102] {
            assert_eq!(
                select_init(state, state, Some(slot)).unwrap().path,
                format!("/z/c/initos/init-{slot}")
            );
        }
        for slot in [None, Some(0), Some(103)] {
            assert_eq!(
                select_init(state, state, slot).unwrap().path,
                "/z/c/home/system/etc/init"
            );
        }
        // A non-executable or directory override cannot hide the shared hook,
        // nor may the other slot's executable take its place.
        fs::set_permissions(&slot101, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            select_init(state, state, Some(101)).unwrap().path,
            "/z/c/home/system/etc/init"
        );
        fs::remove_file(&slot101).unwrap();
        fs::create_dir(&slot101).unwrap();
        assert_eq!(
            select_init(state, state, Some(101)).unwrap().path,
            "/z/c/home/system/etc/init"
        );
        fs::remove_dir(&slot101).unwrap();
        fs::remove_file(&slot102).unwrap();
        fs::write(&slot101, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&slot101, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            select_init(state, state, Some(102)).unwrap().path,
            "/z/c/home/system/etc/init"
        );
        fs::remove_file(&slot101).unwrap();
        // Missing matching hooks retain the canonical shared override.
        for slot in [Some(101), Some(102)] {
            assert_eq!(
                select_init(state, state, slot).unwrap().path,
                "/z/c/home/system/etc/init"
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
        for relative in ["opt/initos/bin/initos-mesh", "opt/ssh-mesh/bin/mesh-init"] {
            let path = dir.path().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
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

    #[test]
    fn unlock_attempt_reseal_failure_after_successful_unlock_is_only_a_warning() {
        use std::cell::Cell;
        // Real recovery ciphertext + real age decryption; unlock/reseal are
        // injected (no actual TPM and no real /z/c STATE).
        let dir = tempdir().unwrap();
        let c_dir = dir.path().join("c");
        fs::create_dir_all(c_dir.join("home")).unwrap(); // c_is_unlocked true
        let c_age = dir.path().join("initos/c.age");
        fs::create_dir_all(c_age.parent().unwrap()).unwrap();
        crate::state::save_recovery(&c_age, "recovery-pass", b"fscrypt-key").unwrap();

        let unlocks = Cell::new(0);
        let reseals = Cell::new(0);
        unlock_attempt(
            &c_dir,
            &c_age,
            "recovery-pass",
            &mut |key| {
                unlocks.set(unlocks.get() + 1);
                assert_eq!(key, b"fscrypt-key");
                Ok(())
            },
            &mut |_| {
                reseals.set(reseals.get() + 1);
                Err("tpm reseal error".into())
            },
        )
        .unwrap();
        assert_eq!(unlocks.get(), 1);
        assert_eq!(reseals.get(), 1);
    }

    #[test]
    fn unlock_attempt_rejects_wrong_password_and_incomplete_unlock() {
        use std::cell::Cell;
        let dir = tempdir().unwrap();
        let c_age = dir.path().join("initos/c.age");
        fs::create_dir_all(c_age.parent().unwrap()).unwrap();
        crate::state::save_recovery(&c_age, "recovery-pass", b"fscrypt-key").unwrap();

        // Wrong recovery password: decryption fails before any unlock call.
        let unlocked = Cell::new(false);
        let result = unlock_attempt(
            &dir.path().join("c"),
            &c_age,
            "wrong-pass",
            &mut |_| -> Result<(), Box<dyn std::error::Error>> {
                unlocked.set(true);
                Ok(())
            },
            &mut |_| Ok(()),
        );
        assert!(result.is_err());
        assert!(!unlocked.get());

        // Decryption succeeds but the filesystem did not unlock: hard error,
        // never a warning and never the locked-state rescue.
        let result = unlock_attempt(
            &dir.path().join("c"), // no home/: c_is_unlocked false
            &c_age,
            "recovery-pass",
            &mut |_| Ok(()),
            &mut |_| Ok(()),
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("did not unlock"));
    }

    #[test]
    fn boot_password_budget_expires_distinctly_without_retry_or_unlock() {
        use std::cell::Cell;
        let dir = tempdir().unwrap();
        let c_dir = dir.path().join("c");
        let c_age = dir.path().join("initos/c.age");

        let reads = Cell::new(0);
        let unlocks = Cell::new(0);
        let result = unlock_c_with_password_seams(
            &c_dir,
            &c_age,
            true,
            &mut |_prompt| {
                reads.set(reads.get() + 1);
                Err(Box::new(crate::cmd::SecretTimeout))
            },
            &mut |_| {
                unlocks.set(unlocks.get() + 1);
                Ok(())
            },
            &mut |_| Ok(()),
        );
        assert!(result.is_err());
        let message = result.unwrap_err().to_string();
        // Distinct timeout routing: names the exhausted boot budget, carries
        // the SecretTimeout text, and never secret material.
        assert!(message.contains("budget expired"), "{message}");
        assert!(message.contains("timed out"), "{message}");
        assert_eq!(reads.get(), 1, "no retry once the budget expired");
        assert_eq!(unlocks.get(), 0);
    }

    #[test]
    fn boot_password_attempts_share_one_budget_and_may_complete_early() {
        use std::cell::Cell;
        let dir = tempdir().unwrap();
        let c_dir = dir.path().join("c");
        let c_age = dir.path().join("initos/c.age");

        let reads = Cell::new(0);
        let unlocks = Cell::new(0);
        let reseals = Cell::new(0);
        let started = Instant::now();
        let result = unlock_c_with_password_seams(
            &c_dir,
            &c_age,
            true,
            &mut |_prompt| {
                reads.set(reads.get() + 1);
                if reads.get() < 3 {
                    Ok("bad".to_owned())
                } else {
                    Ok("good".to_owned())
                }
            },
            &mut |key: &[u8]| {
                unlocks.set(unlocks.get() + 1);
                if key == b"good" {
                    fs::create_dir_all(c_dir.join("home")).unwrap(); // unlocked
                    Ok(())
                } else {
                    Err("recovery key does not match fscrypt policy".into())
                }
            },
            &mut |_| {
                reseals.set(reseals.get() + 1);
                Ok(())
            },
        );
        // Two wrong attempts plus the successful one (3 reads total) all run
        // within a single aggregate budget: 2 failed unlocks, then exactly
        // one success with one reseal (no per-attempt reset can be observed
        // here because the attempts are instant, but the total must stay
        // under the one budget).
        assert!(result.is_ok());
        assert_eq!(reads.get(), 3, "2 bad + 1 good reads, no retry after success");
        assert_eq!(unlocks.get(), 3);
        assert_eq!(reseals.get(), 1);
        assert!(started.elapsed() < boot_password_budget());
    }

    #[test]
    fn boot_password_empty_console_entries_exhaust_attempts_without_unlock() {
        use std::cell::Cell;
        let dir = tempdir().unwrap();
        let c_dir = dir.path().join("c");
        let c_age = dir.path().join("initos/c.age");

        let reads = Cell::new(0);
        let unlocks = Cell::new(0);
        let result = unlock_c_with_password_seams(
            &c_dir,
            &c_age,
            true,
            &mut |_prompt| {
                reads.set(reads.get() + 1);
                Ok(String::new()) // console closed / EOF reads as empty
            },
            &mut |_| {
                unlocks.set(unlocks.get() + 1);
                Ok(())
            },
            &mut |_| Ok(()),
        );
        // EOF semantics preserved: three empty entries, then a hard error -
        // never an unauthenticated unlock and never an unbounded loop.
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("failed to unlock"));
        assert_eq!(reads.get(), 3);
        assert_eq!(unlocks.get(), 0);
    }

    #[test]
    fn boot_password_budget_is_thirty_seconds_and_override_needs_test_mode() {
        let saved_mode = env::var("INITOS_TEST_MODE").ok();
        let saved_budget = env::var("INITOS_TEST_PASSWORD_BUDGET_SECS").ok();
        env::remove_var("INITOS_TEST_MODE");
        env::remove_var("INITOS_TEST_PASSWORD_BUDGET_SECS");
        // Fixed production default: 30 s, no configuration in normal boots.
        assert_eq!(boot_password_budget(), Duration::from_secs(30));
        env::set_var("INITOS_TEST_MODE", "1");
        env::set_var("INITOS_TEST_PASSWORD_BUDGET_SECS", "3");
        assert_eq!(boot_password_budget(), Duration::from_secs(3));
        // Invalid override values are ignored under test mode.
        env::set_var("INITOS_TEST_PASSWORD_BUDGET_SECS", "notanumber");
        assert_eq!(boot_password_budget(), Duration::from_secs(30));
        // Without the signed test mode, the override is ignored entirely -
        // production boots cannot shrink the budget via the environment.
        env::set_var("INITOS_TEST_MODE", "0");
        env::set_var("INITOS_TEST_PASSWORD_BUDGET_SECS", "1");
        assert_eq!(boot_password_budget(), Duration::from_secs(30));
        match saved_mode {
            Some(value) => env::set_var("INITOS_TEST_MODE", value),
            None => env::remove_var("INITOS_TEST_MODE"),
        }
        match saved_budget {
            Some(value) => env::set_var("INITOS_TEST_PASSWORD_BUDGET_SECS", value),
            None => env::remove_var("INITOS_TEST_PASSWORD_BUDGET_SECS"),
        }
    }

    #[test]
    fn tpm_unseal_extends_pcr7_exactly_once_and_failures_never_extend() {
        use std::cell::Cell;
        let dir = tempdir().unwrap();
        let c_dir = dir.path().join("c");
        fs::create_dir_all(c_dir.join("home")).unwrap();

        // Successful unseal + unlock: PCR 7 is extended EXACTLY once.
        let extends = Cell::new(0);
        unlock_c_with_tpm_seams(
            &c_dir,
            &mut || Ok(b"key".to_vec()),
            &mut |_| Ok(()),
            &mut || {
                extends.set(extends.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(extends.get(), 1);

        // Unlock succeeds but the filesystem is not actually unlocked:
        // hard error before the extend, so PCR 7 stays unchanged.
        let bare = dir.path().join("bare");
        unlock_c_with_tpm_seams(
            &bare,
            &mut || Ok(b"key".to_vec()),
            &mut |_| Ok(()),
            &mut || {
                extends.set(extends.get() + 1);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(extends.get(), 1);

        // Unseal failure: no unlock call and no extension at all.
        let dir2 = tempdir().unwrap();
        let unlocked = Cell::new(false);
        let extends2 = Cell::new(0);
        assert!(unlock_c_with_tpm_seams(
            &dir2.path().join("c"),
            &mut || -> Result<Vec<u8>, Box<dyn std::error::Error>> { Err("unseal failed".into()) },
            &mut |_| -> Result<(), Box<dyn std::error::Error>> {
                unlocked.set(true);
                Ok(())
            },
            &mut || {
                extends2.set(extends2.get() + 1);
                Ok(())
            },
        )
        .is_err());
        assert!(!unlocked.get());
        assert_eq!(extends2.get(), 0);
    }

    #[test]
    fn locked_state_rescue_requires_a_published_recovery_ciphertext() {
        let dir = tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        assert!(!locked_state_rescue_possible(state));
        fs::create_dir_all(dir.path().join("initos")).unwrap();
        fs::write(dir.path().join("initos/c.age"), b"ciphertext").unwrap();
        assert!(locked_state_rescue_possible(state));
    }

    #[test]
    fn select_init_rejects_directories_even_with_distro_marker() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir_all(state.join("c/home/system/etc/init")).unwrap();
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
        assert_eq!(select_init(state.to_str().unwrap(), root.to_str().unwrap(), None).unwrap().path, "/sbin/init");
    }

    #[test]
    fn pid1_preserves_filesystem_state_and_generic_handoff_failure_logging() {
        let source = include_str!("boot.rs");
        let boot = source.split("pub fn cmd_boot()").nth(1).unwrap()
            .split("\nfn make_boot_mounts_private").next().unwrap();
        let handoff = boot.split("let init = select_init(").nth(1).unwrap();
        assert!(!handoff.contains("boot_mesh_rescue("));
        assert!(handoff.contains("if init.systemd {"));
        assert!(handoff.contains("boot_log::save_failure()"));
        assert!(handoff.contains("allow_dev_fallback(verified_boot_mode.get())"));
        for source in [boot, include_str!("mount.rs")] {
            assert!(!source.contains("libc::unshare("));
            assert!(!source.contains("libc::setns("));
        }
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
    fn bind_encrypted_state_paths_binds_shared_store_only() {
        // Structural proof over the real function source: the shared store
        // bind (STATE c/nix -> root /nix) is present, and the removed
        // per-root profiles isolation is NOT re-introduced. /nix/var/nix/
        // profiles stays the shared host profile. Generic init lookup
        // does not consult it.
        let source = include_str!("boot.rs");
        let start = source
            .find("fn bind_encrypted_state_paths")
            .expect("bind_encrypted_state_paths present");
        let body = source[start..].split("\nfn ").next().unwrap();
        assert!(
            body.find("join(\"c/nix\")").is_some(),
            "shared store bind present"
        );
        assert!(
            body.find("c/roots").is_none(),
            "no root-local profiles bind may come back: /nix/var/nix/profiles is the shared host profile"
        );
        assert!(
            body.find(".join(root_name)").is_none(),
            "bind_encrypted_state_paths must not re-take the root_name parameter"
        );
        let call = include_str!("boot.rs")
            .find("bind_encrypted_state_paths(state_mount, root_mount)")
            .expect("call site passes only state and root mounts");
        let _ = call;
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
    fn signed_sidecar_recovery_is_local_and_independent_of_home() {
        // Structural proof over the real function source: within
        // boot_locked_state_rescue, the verified module/firmware mounts
        // (mnt/firmware + mnt/modules/<k> bound to lib/*) happen BEFORE the
        // switch_root into the mesh console, and a mount failure explicitly
        // warns that network recovery may lack drivers instead of assuming
        // SSH works. Signature and verity gates are unchanged.
        let source = include_str!("boot.rs");
        let start = source
            .find("fn boot_signed_sidecar_at(")
            .expect("boot_signed_sidecar_at present");
        // Function body: up to the first closing brace at column 0.
        let body = source[start..].split("\n}\n").next().unwrap();
        let mounts = body.find("mount_host_images(state_mount, root, true, boot_partition_id)");
        let switch = body.find("switch_root_with_args(root, init");
        let warn = body.find("may lack drivers");
        let verity_prepare = body.find("prepare_boot_store(&boot_objects(state_mount))");
        assert!(mounts.is_some(), "rescue mounts the verified host images");
        assert!(switch.is_some(), "sidecar switches root");
        assert!(body.contains("verify_image_trusted(image, \"\", true)?"));
        let recovery = body.split("let init = if recovery {").nth(1).unwrap()
            .split("} else {").next().unwrap();
        assert!(recovery.contains("\"/opt/initos/bin/initos-login\""));
        assert!(!recovery.contains("boot_mesh::"));
        assert!(body.contains("if recovery || !c_is_unlocked"));
        assert!(body.contains("if !recovery {"));
        assert!(warn.is_some(), "rescue warns instead of assuming SSH works");
        assert!(
            verity_prepare.is_some(),
            "boot CAS prepared before verity=require mounts"
        );
        let mounts = mounts.unwrap();
        assert!(
            mounts < switch.unwrap(),
            "verified modules/firmware must mount BEFORE the mesh start"
        );
        assert!(
            verity_prepare.unwrap() < mounts,
            "boot store prepared before the mounts"
        );
        // The binds place signed modules and firmware under the rescue /lib.
        assert!(include_str!("boot.rs")
            .contains("bind_if_root_dir_exists(root_mount, \"mnt/firmware\", \"lib/firmware\")"));
        assert!(include_str!("boot.rs")
            .contains("bind_if_root_dir_exists(root_mount, \"mnt/modules\", \"lib/modules\")"));
    }
}

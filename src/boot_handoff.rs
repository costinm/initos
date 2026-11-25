//! Default distro handoff only. Explicit operator programs bypass this module.
use std::{
    fs, io,
    os::{fd::{AsRawFd, FromRawFd}, unix::fs::{OpenOptionsExt, PermissionsExt}},
    path::{Component, Path, PathBuf},
    process::Command,
};

const PATH: &str = "/opt/busybox/bin:/opt/initos/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const MANAGER_DEFAULTS: &str = "[Manager]\nDefaultTimeoutStartSec=5s\nDefaultDeviceTimeoutSec=5s\n";

/// mount_system_filesystems has already mounted a fresh /run in this root.
/// switch_root moves the root with its submounts, retaining this configuration.
/// Use an early-sorting drop-in so later distro/operator drop-ins can override
/// these defaults. Explicit per-unit timeouts (including oneshot services'
/// unlimited start timeout) still win; this is not a boot-wide deadline.
fn systemd_manager_defaults(root: &Path) -> io::Result<()> {
    use std::io::Write;

    let mut directory = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    for name in [c"run", c"systemd", c"system.conf.d"] {
        // /run must already exist: never create a persistent substitute.
        if name != c"run" {
            let result = unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o755) };
            if result != 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
                return Err(io::Error::last_os_error());
            }
        }
        let fd = unsafe {
            libc::openat(directory.as_raw_fd(), name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        directory = unsafe { fs::File::from_raw_fd(fd) };
    }
    // Reject aliases rather than following a symlink out of the selected root
    // (or truncating an existing operator file).
    let fd = unsafe {
        libc::openat(directory.as_raw_fd(), c"10-initos-defaults.conf".as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o644)
    };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    unsafe { fs::File::from_raw_fd(fd) }.write_all(MANAGER_DEFAULTS.as_bytes())
}

// Resolve absolute and relative links as the selected root would, never against
// the initrd's /nix or /usr. Bound link traversal also rejects loops.
pub(super) fn resolve(root: &Path, path: &str) -> io::Result<PathBuf> {
    let mut pending = PathBuf::from(path);
    let mut parts = PathBuf::new();
    let mut links = 0;
    while let Some(component) = pending.components().next() {
        let rest: PathBuf = pending.components().skip(1).collect();
        match component {
            Component::RootDir => parts.clear(),
            Component::ParentDir => { parts.pop(); }
            Component::Normal(part) => {
                parts.push(part);
                if let Ok(link) = fs::read_link(root.join(&parts)) {
                    links += 1;
                    if links > 40 {
                        return Err(io::Error::other("init symlink loop"));
                    }
                    parts.pop();
                    pending = link.join(rest);
                    continue;
                }
            }
            _ => {}
        }
        pending = rest;
    }
    Ok(root.join(parts))
}

fn executable(root: &Path, path: &str) -> bool {
    resolve(root, path).ok().and_then(|p| p.metadata().ok())
        .is_some_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Expose the shared closure without activating it or changing the distro init.
/// /run is already a tmpfs; switch_root and systemd retain that mount.
pub(super) fn shared_nix_links(root: &Path) -> io::Result<()> {
    const PROFILE: &str = "/nix/var/nix/profiles/system";
    if !resolve(root, PROFILE)?.is_dir() {
        return Ok(());
    }
    let link = |target: &str, name: &str| {
        match std::os::unix::fs::symlink(target, root.join("run").join(name)) {
            // Includes operator files, dangling links and native booted-system.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            result => result,
        }
    };
    link(PROFILE, "current-system")?;
    link(PROFILE, "booted-system")?;

    // NixOS exports the driver environment in this generated tmpfiles rule,
    // not as a system-profile /opengl-driver output. Read only this one rule;
    // never run the shared closure's activation or tmpfiles on a Debian root.
    let rules = resolve(root, &format!("{PROFILE}/etc/tmpfiles.d/graphics-driver.conf"))?;
    let contents = match fs::read_to_string(rules) {
        Ok(contents) => contents,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for line in contents.lines() {
        let fields: Vec<_> = line.split_whitespace().map(|s| s.trim_matches('\'')).collect();
        if fields.len() == 7 && fields[0] == "L+" && fields[1] == "/run/opengl-driver"
            && fields[6].starts_with("/nix/store/") && resolve(root, fields[6])?.is_dir()
        {
            link(fields[6], "opengl-driver")?;
            break;
        }
    }
    Ok(())
}

/// Called only for systemd, with this boot's mount result.
/// A pre-existing /mnt/initos directory alone is never evidence of trust.
pub(super) fn link_mesh_unit(root: &Path, signed_sidecar_mounted: bool) -> io::Result<()> {
    if !signed_sidecar_mounted {
        return Ok(());
    }
    const UNIT: &str = "/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service";
    let source = resolve(root, UNIT)?;
    if source != root.join(UNIT.trim_start_matches('/')) || !source.is_file() {
        return Err(io::Error::other("signed sidecar mesh unit missing or aliased"));
    }
    let units = resolve(root, "/etc/systemd/system")?;
    fs::create_dir_all(&units)?;
    let unit = units.join("mesh-init.service");
    match std::os::unix::fs::symlink(UNIT, &unit) {
        Ok(()) => {}
        // Preserve operator units, masks, and dangling links; do not enable them.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::read_link(&unit).ok().as_deref() != Some(Path::new(UNIT)) {
                return Ok(());
            }
        }
        Err(e) => return Err(e),
    }
    let wants = resolve(root, "/etc/systemd/system/sysinit.target.wants")?;
    fs::create_dir_all(&wants)?;
    match std::os::unix::fs::symlink("../mesh-init.service", wants.join("mesh-init.service")) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

fn systemd_environment(command: &mut Command) {
    command.env("HOME", "/root")
        .env("PATH", PATH)
        .env("SYSTEMD_MASK", "local-fs.target remote-fs.target")
        .env("SYSTEMD_FSTAB", "/dev/null");
    // Manager defaults belong in system.conf.d, not environment overrides of
    // /proc/cmdline. Keep the real signed command line visible to systemd.
    // DefaultDeviceTimeoutSec (systemd >= 252) controls device jobs separately
    // from service starts; the old *_DEVICE_TIMEOUT_SEC=0s was not a short
    // manager timeout. Older managers ignore the unknown device setting.
    // Deliberately not SYSTEMD_SULOGIN_FORCE: verified consoles still authenticate.
}

pub(super) fn prepare_environment(root: &Path) -> io::Result<()> {
    systemd_manager_defaults(root)?;
    fs::set_permissions(root.join("tmp"), fs::Permissions::from_mode(0o1777))?;
    let mut command = Command::new("");
    systemd_environment(&mut command);
    for (key, value) in command.get_envs() {
        if let Some(value) = value { std::env::set_var(key, value); }
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct DistroInit {
    pub path: String,
    pub systemd: bool,
}

pub(super) fn select(root: &Path) -> io::Result<DistroInit> {
    // Preserve valid non-systemd /sbin/init, including root-relative symlinks.
    if executable(root, "/sbin/init") {
        let resolved = resolve(root, "/sbin/init")?;
        let systemd = ["/usr/lib/systemd/systemd", "/lib/systemd/systemd"]
            .iter().any(|path| resolve(root, path).is_ok_and(|p| p == resolved))
            || resolved.file_name().is_some_and(|name| name == "systemd");
        return Ok(DistroInit { path: "/sbin/init".into(), systemd });
    }
    for path in ["/usr/lib/systemd/systemd", "/lib/systemd/systemd"] {
        if executable(root, path) {
            return Ok(DistroInit { path: path.into(), systemd: true });
        }
    }
    Err(io::Error::other("no executable distro init; select explicit verified mesh recovery"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_links_require_current_verified_mount_and_preserve_operator_policy() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let target = "/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service";
        let units = root.join("etc/systemd/system");
        program(root, target, "[Service]\nExecStart=/signed/mesh-init\n");
        link_mesh_unit(root, false).unwrap();
        assert!(!units.exists()); // A stale path is not a verified mount.
        link_mesh_unit(root, true).unwrap();
        link_mesh_unit(root, true).unwrap();
        assert_eq!(fs::read_link(units.join("mesh-init.service")).unwrap(), Path::new(target));
        let wants = units.join("sysinit.target.wants/mesh-init.service");
        assert_eq!(fs::read_link(&wants).unwrap(), Path::new("../mesh-init.service"));
        fs::remove_file(&wants).unwrap();
        for operator in ["/dev/null", "/missing/operator.service"] {
            fs::remove_file(units.join("mesh-init.service")).unwrap();
            std::os::unix::fs::symlink(operator, units.join("mesh-init.service")).unwrap();
            link_mesh_unit(root, true).unwrap();
            assert_eq!(fs::read_link(units.join("mesh-init.service")).unwrap(), Path::new(operator));
            assert!(!wants.symlink_metadata().is_ok());
        }
        fs::remove_file(units.join("mesh-init.service")).unwrap();
        fs::write(units.join("mesh-init.service"), "operator").unwrap();
        link_mesh_unit(root, true).unwrap();
        assert_eq!(fs::read_to_string(units.join("mesh-init.service")).unwrap(), "operator");
        fs::remove_file(units.join("mesh-init.service")).unwrap();
        std::os::unix::fs::symlink("/operator/wants", &wants).unwrap();
        link_mesh_unit(root, true).unwrap();
        assert_eq!(fs::read_link(wants).unwrap(), Path::new("/operator/wants"));
    }

    #[test]
    fn mesh_links_resolve_nixos_unit_directory_and_reject_aliased_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let target = "/mnt/initos/opt/initos/lib/systemd/system/mesh-init.service";
        program(root, target, "signed");
        fs::create_dir_all(root.join("etc/systemd")).unwrap();
        fs::create_dir_all(root.join("nix/store/fixture-units")).unwrap();
        std::os::unix::fs::symlink("/nix/store/fixture-units", root.join("etc/systemd/system")).unwrap();
        link_mesh_unit(root, true).unwrap();
        let unit = root.join("nix/store/fixture-units/mesh-init.service");
        assert_eq!(fs::read_link(&unit).unwrap(), Path::new(target));
        fs::remove_file(&unit).unwrap();
        fs::write(&unit, "declarative operator unit").unwrap();
        link_mesh_unit(root, true).unwrap();
        assert_eq!(fs::read_to_string(unit).unwrap(), "declarative operator unit");
        let source = root.join(target.trim_start_matches('/'));
        fs::remove_file(&source).unwrap();
        std::os::unix::fs::symlink("/operator/unit", source).unwrap();
        assert!(link_mesh_unit(root, true).is_err());
    }

    fn program(root: &Path, path: &str, contents: &str) {
        let path = root.join(path.trim_start_matches('/'));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn fixture() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        for dir in ["etc", "run", "tmp"] {
            fs::create_dir(temp.path().join(dir)).unwrap();
        }
        temp
    }

    #[test]
    fn shared_nix_links_use_profile_graphics_rule_without_activation() {
        // The same preparation applies to Debian and NixOS.
        for nixos in [false, true] {
            let temp = fixture();
            let root = temp.path();
            if nixos { fs::write(root.join("etc/NIXOS"), "").unwrap(); }
            shared_nix_links(root).unwrap();
            assert!(!root.join("run/current-system").symlink_metadata().is_ok());
            let profile = "/nix/var/nix/profiles/system";
            fs::create_dir_all(root.join("nix/var/nix/profiles")).unwrap();
            fs::create_dir_all(root.join("nix/store/fixture-system")).unwrap();
            std::os::unix::fs::symlink("/nix/store/fixture-system",
                root.join(profile.trim_start_matches('/'))).unwrap();
            program(root, "/nix/store/fixture-system/activate", "must not execute");
            shared_nix_links(root).unwrap();
            for name in ["current-system", "booted-system"] {
                assert_eq!(fs::read_link(root.join("run").join(name)).unwrap(), Path::new(profile));
            }
            assert!(!root.join("run/opengl-driver").symlink_metadata().is_ok());
            let rules = "/nix/store/fixture-system/etc/tmpfiles.d/graphics-driver.conf";
            program(root, rules,
                "'L+' '/run/opengl-driver' '-' '-' '-' '-' /nix/store/fixture-graphics-drivers\n\
                 'r' '/run/opengl-driver-32' '-' '-' '-' '-'\n");
            shared_nix_links(root).unwrap(); // Missing driver output must not dangle.
            assert!(!root.join("run/opengl-driver").symlink_metadata().is_ok());
            fs::create_dir_all(root.join("nix/store/fixture-graphics-drivers")).unwrap();
            shared_nix_links(root).unwrap();
            assert_eq!(fs::read_link(root.join("run/opengl-driver")).unwrap(),
                Path::new("/nix/store/fixture-graphics-drivers"));
            // Do not rewrite a real booted generation, operator file or dangling link.
            fs::remove_file(root.join("run/booted-system")).unwrap();
            std::os::unix::fs::symlink("/nix/store/native-booted", root.join("run/booted-system")).unwrap();
            fs::remove_file(root.join("run/current-system")).unwrap();
            fs::write(root.join("run/current-system"), "operator").unwrap();
            fs::remove_file(root.join("run/opengl-driver")).unwrap();
            std::os::unix::fs::symlink("/operator/graphics", root.join("run/opengl-driver")).unwrap();
            shared_nix_links(root).unwrap();
            assert_eq!(fs::read_link(root.join("run/booted-system")).unwrap(), Path::new("/nix/store/native-booted"));
            assert_eq!(fs::read_to_string(root.join("run/current-system")).unwrap(), "operator");
            assert_eq!(fs::read_link(root.join("run/opengl-driver")).unwrap(), Path::new("/operator/graphics"));
        }
    }

    #[test]
    fn transient_manager_defaults_only_for_normal_systemd_handoff() {
        for systemd in [false, true] {
            let temp = fixture();
            let root = temp.path();
            program(root, if systemd { "/usr/lib/systemd/systemd" } else { "/sbin/init" }, "fixture");
            let init = select(root).unwrap();
            // Same systemd-only gate as the normal boot path; explicit operator
            // programs and mesh recovery bypass distro preparation altogether.
            if init.systemd {
                systemd_manager_defaults(root).unwrap();
            }
            let config = root.join("run/systemd/system.conf.d/10-initos-defaults.conf");
            assert_eq!(config.exists(), systemd);
            if systemd {
                assert_eq!(fs::read_to_string(config).unwrap(),
                    "[Manager]\nDefaultTimeoutStartSec=5s\nDefaultDeviceTimeoutSec=5s\n");
            }
            assert!(!root.join("etc/systemd").exists());
        }
        let mut command = Command::new("");
        systemd_environment(&mut command);
        assert_eq!(command.get_envs().find(|(name, _)| *name == "PATH").unwrap().1,
            Some(std::ffi::OsStr::new(PATH)));
        for key in ["SYSTEMD_PROC_CMDLINE", "SYSTEMD_CONFTXT", "SYSTEMD_DEFAULT_DEVICE_TIMEOUT_SEC"] {
            assert!(!command.get_envs().any(|(name, _)| name == key));
        }
    }

    #[test]
    fn manager_defaults_require_run_and_reject_symlinked_components() {
        let outside = tempfile::tempdir().unwrap();
        for component in ["run", "run/systemd", "run/systemd/system.conf.d",
            "run/systemd/system.conf.d/10-initos-defaults.conf"] {
            let temp = fixture();
            let path = temp.path().join(component);
            if component == "run" {
                fs::remove_dir(&path).unwrap();
                assert!(systemd_manager_defaults(temp.path()).is_err());
                assert!(!path.exists());
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
            }
            std::os::unix::fs::symlink(outside.path(), &path).unwrap();
            assert!(systemd_manager_defaults(temp.path()).is_err());
            assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn manager_defaults_preserve_existing_operator_configuration() {
        let temp = fixture();
        let root = temp.path();
        program(root, "/etc/systemd/system.conf", "[Manager]\nDefaultTimeoutStopSec=30s\n");
        program(root, "/run/systemd/system.conf.d/90-operator.conf",
            "[Manager]\nDefaultTimeoutStartSec=20s\n");
        systemd_manager_defaults(root).unwrap();
        assert!(fs::read_to_string(root.join("run/systemd/system.conf.d/90-operator.conf"))
            .unwrap().contains("DefaultTimeoutStartSec=20s"));
        assert!(fs::read_to_string(root.join("etc/systemd/system.conf"))
            .unwrap().contains("DefaultTimeoutStopSec=30s"));
        assert!(systemd_manager_defaults(root).is_err()); // Never truncate existing files.
    }

    #[test]
    fn distro_markers_and_profiles_do_not_change_generic_selection() {
        let temp = fixture();
        let root = temp.path();
        fs::write(root.join("etc/NIXOS"), "").unwrap();
        for name in ["activate", "init", "bin/init", "systemd/lib/systemd/systemd"] {
            program(root, &format!("/nix/var/nix/profiles/system/{name}"), "not a generic init");
        }
        assert!(select(root).is_err());
        for name in ["current-system", "booted-system"] {
            std::os::unix::fs::symlink("/stale", root.join("run").join(name)).unwrap();
        }
        program(root, "/usr/lib/systemd/systemd", "systemd fixture");
        let init = select(root).unwrap();
        assert!(init.systemd);
        assert_eq!(init.path, "/usr/lib/systemd/systemd");
        program(root, "/sbin/init", "non-systemd fixture");
        let init = select(root).unwrap();
        assert!(!init.systemd);
        assert_eq!(init.path, "/sbin/init");
        for name in ["current-system", "booted-system"] {
            assert_eq!(fs::read_link(root.join("run").join(name)).unwrap(), Path::new("/stale"));
        }
        assert_eq!(fs::metadata(root.join("tmp")).unwrap().permissions().mode() & 0o7777, 0o755);
    }

    #[test]
    fn systemd_fallback_rejects_non_executable_files_and_directories() {
        let temp = fixture();
        let root = temp.path();
        fs::create_dir_all(root.join("sbin/init")).unwrap();
        program(root, "/usr/lib/systemd/systemd", "not executable");
        fs::set_permissions(root.join("usr/lib/systemd/systemd"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(select(root).is_err());
        program(root, "/lib/systemd/systemd", "fallback");
        let init = select(root).unwrap();
        assert!(init.systemd);
        assert_eq!(init.path, "/lib/systemd/systemd");
    }

    #[test]
    fn root_relative_absolute_links_chains_and_loops() {
        let temp = fixture();
        program(temp.path(), "/nix/store/generation/systemd/lib/systemd/systemd", "fixture");
        fs::create_dir_all(temp.path().join("sbin")).unwrap();
        std::os::unix::fs::symlink("/nix/store/generation/systemd/lib/systemd/systemd", temp.path().join("sbin/init")).unwrap();
        let init = select(temp.path()).unwrap();
        assert_eq!(init.path, "/sbin/init");
        assert!(init.systemd);
        std::os::unix::fs::symlink("init", temp.path().join("sbin/chained-init")).unwrap();
        assert!(executable(temp.path(), "/sbin/chained-init"));
        std::os::unix::fs::symlink("/loop", temp.path().join("loop")).unwrap();
        assert!(resolve(temp.path(), "/loop").is_err());
    }

}

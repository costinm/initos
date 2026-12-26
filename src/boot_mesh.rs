//! Boot-only preparation. Persistent manifests belong to the installer.
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub(super) const INIT: &str = "/opt/ssh-mesh/bin/mesh-init";
const LOGS: &str = "/home/ssh-mesh/logs";
const DEFAULTS: &str = "/opt/initos/share/mesh-init/defaults";

fn under(root: &Path, path: &str) -> PathBuf {
    root.join(path.trim_start_matches('/'))
}

pub(super) fn prepare(root: &Path) -> io::Result<()> {
    prepare_with(root, |path, id| {
        std::os::unix::fs::chown(path, Some(id), Some(id))
    })
}

fn prepare_with(root: &Path, own: impl Fn(&Path, u32) -> io::Result<()>) -> io::Result<()> {
    reject_console_collision(&under(root, "/home/admin/etc/mesh-init"))?;
    env::set_var("HOME", "/home/admin");
    env::set_var("PATH", "/opt/ssh-mesh/bin:/opt/initos/bin:/opt/dmesh/bin:/opt/busybox/bin:/run/current-system/sw/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
    env::set_var(
        "MESH_SCHEMA_DIR",
        "/opt/dmesh/etc/schemas:/opt/ssh-mesh/share/mesh/schemas",
    );
    // Use mesh-init's root defaults, not path overrides inherited from boot.
    for key in [
        "MESH_INIT_DIR",
        "MESH_HOME",
        "MESH_HOME_BASE",
        "MESH_INIT_DEFAULTS_DIR",
        "MESH_LOG_DIR",
    ] {
        env::remove_var(key);
    }
    // A read-only fallback also disables mesh-init's startup seeding.
    env::set_var("MESH_INIT_FALLBACK_DIR", DEFAULTS);
    for path in [
        &under(root, LOGS),
        &under(root, "/run/mesh"),
    ] {
        fs::create_dir_all(path)?;
    }
    own(&under(root, LOGS), 150)?;
    // Do not chown existing service-controlled entries or follow a symlink.
    for relative in ["/home/net", "/home/net/log"] {
        use std::os::unix::fs::DirBuilderExt;
        let path = under(root, relative);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => own(&path, 1006)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists
                && path.symlink_metadata()?.is_dir() => {}
            Err(e) => return Err(e),
        }
    }
    for name in ["ssh-mesh.toml", "lmesh.toml", "init-host-hook.toml"] {
        if !under(root, DEFAULTS).join(name).is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("signed package missing {name}"),
            ));
        }
    }
    crate::boot_eprintln!("initos: prepared direct mesh-init PID 1 with signed defaults and operator overrides");
    Ok(())
}

fn reject_console_collision(config: &Path) -> io::Result<()> {
    // Legacy unit names still require an explicit operator review.
    if fs::symlink_metadata(config.join("initos-console.toml")).is_ok() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "legacy initos-console.toml requires review before booting mesh-init (no files migrated)"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn console_collision_preserves_operator_files() {
        // prepare changes process environment, so isolate it from other tests.
        if env::var_os("INITOS_CONSOLE_MODES_TEST").is_none() {
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "boot::boot_mesh::tests::console_collision_preserves_operator_files"])
                .env("INITOS_CONSOLE_MODES_TEST", "1")
                .status().unwrap();
            assert!(status.success());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("init-console.toml"), "custom UID1000 console").unwrap();
        reject_console_collision(&config).unwrap();
        assert_eq!(fs::read_to_string(config.join("init-console.toml")).unwrap(),
            "custom UID1000 console");
        // An old installed second identity must be reviewed, never deleted or
        // allowed to race for the tty. Count dangling operator links too.
        std::os::unix::fs::symlink("/missing", config.join("initos-console.toml")).unwrap();
        let error = reject_console_collision(&config).unwrap_err();
        assert!(error.to_string().contains("requires review"));
        assert_eq!(fs::read_link(config.join("initos-console.toml")).unwrap(), Path::new("/missing"));
        fs::remove_file(config.join("init-console.toml")).unwrap();
        assert!(reject_console_collision(&config).is_err());
        assert!(fs::symlink_metadata(config.join("init-console.toml")).is_err());
    }

    #[test]
    fn normal_preparation_never_publishes_manifests() {
        if env::var_os("INITOS_MESH_PREPARE_TEST").is_none() {
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "boot::boot_mesh::tests::normal_preparation_never_publishes_manifests"])
                .env("INITOS_MESH_PREPARE_TEST", "1")
                .status().unwrap();
            assert!(status.success());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let defaults = under(dir.path(), DEFAULTS);
        fs::create_dir_all(&defaults).unwrap();
        for name in ["ssh-mesh.toml", "lmesh.toml", "init-host-hook.toml"] {
            fs::write(defaults.join(name), "signed").unwrap();
        }
        let config = under(dir.path(), "/home/admin/etc/mesh-init");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("ssh-mesh.toml"), "operator").unwrap();
        std::os::unix::fs::symlink("/missing", config.join("lmesh.toml")).unwrap();
        env::set_var("MESH_INIT_DIR", "/wrong-init");
        env::set_var("MESH_HOME", "/wrong-user-home");
        env::set_var("MESH_HOME_BASE", "/wrong-home");
        env::set_var("MESH_INIT_DEFAULTS_DIR", "/wrong-defaults-dir");
        env::set_var("MESH_LOG_DIR", "/wrong-log-dir");
        env::set_var("MESH_INIT_FALLBACK_DIR", "/wrong-defaults");
        prepare_with(dir.path(), |path, id| {
            assert_eq!(id, if path == under(dir.path(), LOGS) { 150 } else { 1006 });
            Ok(())
        }).unwrap();
        assert!(under(dir.path(), "/home/net/log").is_dir());
        assert_eq!(env::var("HOME").unwrap(), "/home/admin");
        assert!(env::var_os("MESH_INIT_DIR").is_none());
        assert!(env::var_os("MESH_HOME").is_none());
        assert!(env::var_os("MESH_HOME_BASE").is_none());
        assert_eq!(env::var("MESH_INIT_FALLBACK_DIR").unwrap(), DEFAULTS);
        assert!(env::var_os("MESH_INIT_DEFAULTS_DIR").is_none());
        assert!(env::var_os("MESH_LOG_DIR").is_none());
        assert_eq!(fs::read_to_string(config.join("ssh-mesh.toml")).unwrap(), "operator");
        assert_eq!(fs::read_link(config.join("lmesh.toml")).unwrap(), Path::new("/missing"));
        assert_eq!(fs::read_dir(&config).unwrap().count(), 2);
        fs::remove_dir_all(&config).unwrap();
        prepare_with(dir.path(), |_, _| Ok(())).unwrap();
        assert!(!config.exists());
    }
}

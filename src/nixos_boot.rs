//! Explicit NixOS launcher only: never called by generic root handoff.
use std::fs;
use std::io;
use std::os::unix::{fs::symlink, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

const DEFAULT_PROFILE: &str = "/nix/var/nix/profiles/system";
const PROFILE_FILE: &str = "/etc/initos/nixos-profile";

pub(crate) fn state_config(roots: &Path) -> Option<PathBuf> {
    Some(roots.parent()?.join("initos/etc"))
}

fn profile_path(value: &str) -> io::Result<PathBuf> {
    let value = value.trim_end_matches('\n');
    if value == DEFAULT_PROFILE {
        return Ok(PathBuf::from(value));
    }
    let name = value
        .strip_prefix("/nix/var/nix/profiles/system-profiles/")
        .or_else(|| value.strip_prefix("/nix/var/nix/profiles/initos/"))
        .ok_or_else(|| invalid("expected standard or named NixOS profile"))?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || name == "."
        || name == ".."
    {
        return Err(invalid("invalid per-root profile name"));
    }
    Ok(PathBuf::from(value))
}

fn root_profile(root: &Path, config: Option<&Path>, name: Option<&str>) -> io::Result<PathBuf> {
    use crate::boot::boot_handoff::resolve;

    if let (Some(config), Some(name)) = (config, name) {
        if name.is_empty() || name.starts_with('.') || name.contains('/')
            || name.chars().any(char::is_control)
        {
            return Err(invalid("invalid NixOS root name"));
        }
        let selector = config.join("nixos-profiles").join(name);
        match fs::symlink_metadata(&selector) {
            Ok(metadata) if metadata.is_file() => return profile_path(&fs::read_to_string(selector)?),
            Ok(_) => return Err(invalid("NixOS profile selector must be a regular file")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }

    // Resolve the parent separately so a dangling explicit selector is an
    // error, not a request to boot a different profile.
    let policy = resolve(root, "/etc/initos")?.join("nixos-profile");
    match fs::symlink_metadata(policy) {
        Ok(_) => profile_path(&fs::read_to_string(resolve(root, PROFILE_FILE)?)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if resolve(root, "/etc/NIXOS")?.is_file() {
                Ok(PathBuf::from(DEFAULT_PROFILE))
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

fn generation(name: &str, profile: &str) -> Option<u64> {
    let number = name
        .strip_prefix(profile)?
        .strip_prefix('-')?
        .strip_suffix("-link")?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().filter(|n| *n > 0)
}

#[derive(Debug)]
struct Entry {
    number: u64,
    system: PathBuf,
    date: String,
}

fn date(seconds: u64) -> io::Result<String> {
    let seconds = seconds
        .try_into()
        .map_err(|_| invalid("generation date overflow"))?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: valid pointers; gmtime_r initializes tm on success.
    let tm = unsafe {
        if libc::gmtime_r(&seconds, tm.as_mut_ptr()).is_null() {
            return Err(invalid("invalid generation date"));
        }
        tm.assume_init()
    };
    Ok(format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    ))
}

#[cfg(test)]
fn entry(link: &Path, number: u64, store: &Path) -> io::Result<Entry> {
    entry_at(link, number, store, store)
}

fn resolve_in_store(store: &Path, mounted_store: &Path, path: &Path) -> io::Result<PathBuf> {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::path::Component;

    let rel = path
        .strip_prefix(store)
        .map_err(|_| invalid("path escapes nix store"))?;
    let mut pending: VecDeque<OsString> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            Component::ParentDir => Some(OsString::from("..")),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => None,
        })
        .collect();
    let mut parts: Vec<OsString> = Vec::new();
    let mut links = 0usize;

    while let Some(comp) = pending.pop_front() {
        if comp == ".." {
            if parts.pop().is_none() {
                return Err(invalid("symlink escapes nix store"));
            }
            continue;
        }
        if comp == "." {
            continue;
        }
        parts.push(comp);
        let mut candidate = mounted_store.to_path_buf();
        for part in &parts {
            candidate.push(part);
        }
        if let Ok(link) = fs::read_link(&candidate) {
            links += 1;
            if links > 40 {
                return Err(invalid("nix store symlink loop"));
            }
            parts.pop();
            let link_rel = if link.is_absolute() {
                parts.clear();
                link.strip_prefix(store)
                    .map_err(|_| invalid("absolute symlink escapes nix store"))?
            } else {
                &link
            };
            let mut extra: Vec<OsString> = Vec::new();
            for c in link_rel.components() {
                match c {
                    Component::Normal(s) => extra.push(s.to_os_string()),
                    Component::ParentDir => extra.push(OsString::from("..")),
                    Component::CurDir => {}
                    Component::RootDir | Component::Prefix(_) => {
                        return Err(invalid("unexpected root component in nix store symlink"));
                    }
                }
            }
            for item in extra.into_iter().rev() {
                pending.push_front(item);
            }
        }
    }

    if parts.is_empty() {
        return Err(invalid("resolved path points to store root"));
    }
    let mut result = mounted_store.to_path_buf();
    for part in parts {
        result.push(part);
    }
    Ok(result)
}

fn validate_system(system: &Path, store: &Path, mounted_store: &Path) -> io::Result<()> {
    let name = system
        .strip_prefix(store)
        .ok()
        .filter(|p| p.components().count() == 1)
        .ok_or_else(|| invalid("generation must point directly into the store"))?;
    let canonical_store = fs::canonicalize(mounted_store)?;
    let mounted = mounted_store.join(name);
    if fs::canonicalize(&mounted)? != canonical_store.join(name) {
        return Err(invalid("generation must point directly into the store"));
    }
    for executable in ["activate", "systemd/lib/systemd/systemd"] {
        use std::os::unix::fs::PermissionsExt;
        // Before switch_root, absolute and relative closure symlinks must
        // resolve inside the mounted store rather than the initrd's /nix.
        let executable = resolve_in_store(store, mounted_store, &system.join(executable))?;
        let metadata = fs::metadata(executable)?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(invalid("generation lacks executable activation or systemd"));
        }
    }
    Ok(())
}

fn entry_at(link: &Path, number: u64, store: &Path, mounted_store: &Path) -> io::Result<Entry> {
    let system = fs::read_link(link)?;
    // A generation must point directly to an immutable store directory, not
    // another profile, root, relative path or mutable symlink.
    validate_system(&system, store, mounted_store)?;
    let seconds = fs::symlink_metadata(link)?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| invalid("generation predates epoch"))?
        .as_secs();
    Ok(Entry {
        number,
        system,
        date: date(seconds)?,
    })
}

fn validate_profile_link(profile: &Path) -> io::Result<(PathBuf, u64)> {
    let name = profile
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid("invalid profile"))?;
    let default = fs::read_link(profile)?;
    let current = default
        .to_str()
        .and_then(|n| generation(n, name))
        .ok_or_else(|| invalid("profile must point to its own generation link"))?;
    Ok((default, current))
}

fn entries(profile: &Path, store: &Path) -> io::Result<Vec<Entry>> {
    entries_at(profile, store, store)
}

fn entries_at(profile: &Path, store: &Path, mounted_store: &Path) -> io::Result<Vec<Entry>> {
    let parent = profile
        .parent()
        .ok_or_else(|| invalid("profile has no parent"))?;
    let name = profile
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid("invalid profile"))?;
    let (default, current) = validate_profile_link(profile)?;
    let mut older = Vec::new();
    for item in fs::read_dir(parent)? {
        let item = item?;
        if let Some(number) = item.file_name().to_str().and_then(|n| generation(n, name)) {
            if number < current {
                older.push((number, item.path()));
            }
        }
    }
    older.sort_by(|a, b| b.0.cmp(&a.0));
    let mut result = vec![entry_at(&parent.join(default), current, store, mounted_store)?];
    for (number, path) in older {
        if result.len() >= 3 {
            break;
        }
        match entry_at(&path, number, store, mounted_store) {
            Ok(entry) => result.push(entry),
            Err(e) => crate::boot_eprintln!(
                "initos: skipping invalid NixOS generation {}: {}",
                path.display(),
                e
            ),
        }
    }
    Ok(result)
}

pub(crate) const SELECTED_SYSTEM: &str = "INITOS_NIXOS_SYSTEM";

fn root_entries(root: &Path, nix: &Path) -> io::Result<Vec<Entry>> {
    let config = root.parent().and_then(state_config);
    let profile = root_profile(root, config.as_deref(), root.file_name().and_then(|name| name.to_str()))?;
    let profile = nix.join(profile.strip_prefix("/nix").map_err(|_| invalid("invalid profile"))?);
    entries_at(&profile, Path::new("/nix/store"), &nix.join("store"))
}

pub(crate) fn generation_for_root(root: &Path, nix: &Path, number: u64) -> io::Result<PathBuf> {
    root_entries(root, nix)?.into_iter().find(|entry| entry.number == number)
        .map(|entry| entry.system)
        .ok_or_else(|| invalid("generation is not available in the root menu"))
}

/// Snapshot a NixOS root against the same shared store it receives at boot.
/// Return immutable store paths, never profile links that can drift during input.
pub(crate) fn menu_entries(root: &Path, nix: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    Ok(root_entries(root, nix)?
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            (format!("{}generation {} ({})", if index == 0 { "default " } else { "" },
                entry.number, entry.date), entry.system)
        })
        .collect())
}

fn boot_system(profile: &Path, store: &Path, pinned: Option<PathBuf>) -> io::Result<PathBuf> {
    if let Some(system) = pinned {
        validate_profile_link(profile)?;
        validate_system(&system, store, store)?;
        Ok(system)
    } else {
        Ok(entries(profile, store)?.remove(0).system)
    }
}

fn check_boot_privileges(pid: u32, euid: u32) -> io::Result<()> {
    if pid != 1 || euid != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("nixos-boot requires PID 1 and uid 0 (got pid={pid} euid={euid})"),
        ));
    }
    Ok(())
}

fn runtime_links(run: &Path, system: &Path) -> io::Result<()> {
    for name in ["current-system", "booted-system"] {
        let path = run.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => fs::remove_file(&path)?,
            Ok(_) => return Err(invalid("refusing non-symlink runtime generation path")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        symlink(system, path)?;
    }
    Ok(())
}

fn activate(system: &Path, run: &Path) -> io::Result<PathBuf> {
    runtime_links(run, system)?;
    if !Command::new(system.join("activate")).status()?.success() {
        return Err(invalid(
            "selected NixOS activation failed; refusing handoff",
        ));
    }
    runtime_links(run, system)?;
    Ok(system.join("systemd/lib/systemd/systemd"))
}

/// Called by the installed/signed NixOS launcher on the already selected root.
/// Nothing here changes the default profile or root selection.
pub fn boot() -> Result<(), Box<dyn std::error::Error>> {
    check_boot_privileges(std::process::id(), unsafe { libc::geteuid() })?;
    let root = std::env::var("INITOS_ROOT").ok();
    std::env::remove_var("INITOS_ROOT");
    let profile = root_profile(Path::new("/"), Some(Path::new("/z/c/initos/etc")), root.as_deref())?;
    // The root menu is the only interactive wait. Explicit roots, standalone
    // launchers and unavailable consoles all take the default immediately.
    let selected = std::env::var_os(SELECTED_SYSTEM).map(PathBuf::from);
    let one_time = selected.is_some();
    let system = boot_system(&profile, Path::new("/nix/store"), selected)?;
    std::env::remove_var(SELECTED_SYSTEM);
    if one_time {
        eprintln!("initos: NixOS one-time generation: {}", system.display());
    } else {
        eprintln!("initos: NixOS generation: {}", system.display());
    }
    let manager = activate(&system, Path::new("/run"))?;
    Err(Command::new(manager).arg("--system").exec().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn system(store: &Path, name: &str, success: bool) -> PathBuf {
        let system = store.join(name);
        fs::create_dir_all(system.join("systemd/lib/systemd")).unwrap();
        for (name, body) in [
            (
                "activate",
                if success {
                    "#!/bin/sh\nexit 0\n"
                } else {
                    "#!/bin/sh\nexit 1\n"
                },
            ),
            ("systemd/lib/systemd/systemd", "#!/bin/sh\nexit 0\n"),
        ] {
            fs::write(system.join(name), body).unwrap();
            fs::set_permissions(system.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        system
    }

    #[test]
    fn defaults_only_for_nixos_roots_without_an_explicit_profile() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("etc/initos")).unwrap();
        assert!(root_profile(root, None, None).is_err());
        fs::write(root.join("etc/NIXOS"), "").unwrap();
        assert_eq!(root_profile(root, None, None).unwrap(), Path::new(DEFAULT_PROFILE));

        let policy = root.join("etc/initos/nixos-profile");
        symlink("missing", &policy).unwrap();
        assert!(root_profile(root, None, None).is_err());
        fs::remove_file(&policy).unwrap();
        fs::write(&policy, "/nix/var/nix/profiles/system-profiles/testing\n").unwrap();
        assert_eq!(root_profile(root, None, None).unwrap(), Path::new("/nix/var/nix/profiles/system-profiles/testing"));
        let config = dir.path().join("config");
        fs::create_dir_all(config.join("nixos-profiles")).unwrap();
        fs::write(config.join("nixos-profiles/ROOTA"), DEFAULT_PROFILE).unwrap();
        assert_eq!(root_profile(root, Some(&config), Some("ROOTA")).unwrap(), Path::new(DEFAULT_PROFILE));
        assert!(root_profile(root, Some(&config), Some("../ROOTA")).is_err());
    }

    #[test]
    fn parses_standard_and_named_profiles_and_own_generation_links() {
        assert_eq!(profile_path(DEFAULT_PROFILE).unwrap(), Path::new(DEFAULT_PROFILE));
        assert!(profile_path("/nix/var/nix/profiles/system-profiles/testing").is_ok());
        for good in ["ROOTA", "ROOT101", "arbitrary-nixos"] {
            assert!(profile_path(&format!("/nix/var/nix/profiles/initos/{good}\n")).is_ok());
        }
        for bad in [
            "/nix/var/nix/profiles/system-profiles/../system",
            "/nix/var/nix/profiles/initos/../other",
            "/nix/var/nix/profiles/initos/.",
            "/nix/var/nix/profiles/initos/a\nb",
        ] {
            assert!(profile_path(bad).is_err());
        }
        assert_eq!(generation("root-12-link", "root"), Some(12));
        for bad in [
            "other-12-link",
            "../root-12-link",
            "root-0-link",
            "root--1-link",
        ] {
            assert_eq!(generation(bad, "root"), None);
        }
    }

    #[test]
    fn snapshot_is_default_then_two_older_never_another_root_or_newer() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp.path().join("store");
        let profiles = temp.path().join("profiles");
        fs::create_dir(&profiles).unwrap();
        for n in 1..=5 {
            let target = system(&store, &format!("system-{n}"), true);
            symlink(target, profiles.join(format!("root-{n}-link"))).unwrap();
        }
        symlink("root-4-link", profiles.join("root")).unwrap();
        symlink("/outside", profiles.join("other-99-link")).unwrap();
        let selected = entries(&profiles.join("root"), &store).unwrap();
        assert_eq!(
            selected.iter().map(|e| e.number).collect::<Vec<_>>(),
            vec![4, 3, 2]
        );
        assert!(selected[0].date.contains(" UTC"));
        fs::remove_file(profiles.join("root-3-link")).unwrap();
        symlink(store.join("system-5"), profiles.join("root-3-link")).unwrap();
        assert_eq!(selected[1].system, store.join("system-3"));
        // Even if the generation link drifts after the menu snapshot, actual
        // activation and manager handoff still use the originally chosen path.
        let run = temp.path().join("run");
        fs::create_dir(&run).unwrap();
        let manager = activate(&selected[1].system, &run).unwrap();
        assert_eq!(manager, store.join("system-3/systemd/lib/systemd/systemd"));
        assert_eq!(
            fs::read_link(run.join("current-system")).unwrap(),
            store.join("system-3")
        );
        assert_eq!(
            fs::read_link(profiles.join("root")).unwrap(),
            Path::new("root-4-link")
        );
    }

    #[test]
    fn rejects_mutable_targets_and_cross_profile_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp.path().join("store");
        let target = system(&store, "system", true);
        symlink(&target, store.join("mutable")).unwrap();
        let link = temp.path().join("root-1-link");
        symlink(store.join("mutable"), &link).unwrap();
        assert!(entry(&link, 1, &store).is_err());
        symlink("../other/root-1-link", temp.path().join("root")).unwrap();
        assert!(entries(&temp.path().join("root"), &store).is_err());
    }

    #[test]
    fn launcher_never_prompts_and_pinned_system_does_not_follow_profile_drift() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp.path().join("store");
        let old = system(&store, "old", true);
        let default = system(&store, "default", true);
        let profile = temp.path().join("root");
        symlink(&old, temp.path().join("root-1-link")).unwrap();
        symlink(&default, temp.path().join("root-2-link")).unwrap();
        symlink("root-2-link", &profile).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(boot_system(&profile, &store, None).unwrap(), default);
        fs::remove_file(temp.path().join("root-1-link")).unwrap();
        symlink(&default, temp.path().join("root-1-link")).unwrap();
        assert_eq!(boot_system(&profile, &store, Some(old.clone())).unwrap(), old);
        assert!(boot_system(&profile, &store, Some(profile.clone())).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn pre_mount_snapshot_resolves_absolute_executable_closure_links() {
        let temp = tempfile::tempdir().unwrap();
        let nix = temp.path().join("nix");
        let store = nix.join("store");
        let target = system(&store, "system", true);
        let executable = target.join("systemd/lib/systemd/systemd");
        fs::remove_file(&executable).unwrap();
        fs::create_dir_all(store.join("manager/bin")).unwrap();
        fs::write(store.join("manager/bin/systemd"), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(store.join("manager/bin/systemd"),
            fs::Permissions::from_mode(0o755)).unwrap();
        symlink("/nix/store/manager/bin/systemd", executable).unwrap();
        let link = temp.path().join("root-1-link");
        symlink("/nix/store/system", &link).unwrap();
        assert_eq!(entry_at(&link, 1, Path::new("/nix/store"), &store).unwrap().system,
            Path::new("/nix/store/system"));
        fs::remove_file(&link).unwrap();
        symlink("/nix/store/../outside", &link).unwrap();
        assert!(entry_at(&link, 1, Path::new("/nix/store"), &store).is_err());
    }

    #[test]
    fn handoff_uses_selected_activation_manager_and_runtime_links_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let chosen = system(&temp.path().join("store"), "chosen", true);
        let run = temp.path().join("run");
        fs::create_dir(&run).unwrap();
        // The actual fixture activation checks the pre-activation links too.
        let trace = temp.path().join("activated");
        fs::write(chosen.join("activate"), format!(
            "#!/bin/sh\n[ \"$(readlink '{}')\" = '{}' ] || exit 7\n[ \"$(readlink '{}')\" = '{}' ] || exit 8\ntouch '{}'\n",
            run.join("current-system").display(), chosen.display(),
            run.join("booted-system").display(), chosen.display(), trace.display()
        )).unwrap();
        let manager = activate(&chosen, &run).unwrap();
        assert!(trace.is_file());
        assert_eq!(manager, chosen.join("systemd/lib/systemd/systemd"));
        for name in ["current-system", "booted-system"] {
            assert_eq!(fs::read_link(run.join(name)).unwrap(), chosen);
        }
        assert!(Command::new(manager)
            .arg("--system")
            .status()
            .unwrap()
            .success());
        let broken = system(&temp.path().join("store"), "broken", false);
        assert!(activate(&broken, &run).is_err());
        fs::remove_file(run.join("current-system")).unwrap();
        fs::create_dir(run.join("current-system")).unwrap();
        assert!(activate(&chosen, &run).is_err());
    }

    #[test]
    fn validate_system_accepts_symlinked_parents_and_custom_store_layout() {
        let temp = tempfile::tempdir().unwrap();
        let real_parent = temp.path().join("real");
        let custom_store = real_parent.join("custom-store");
        let target = system(&custom_store, "gen-1", true);
        let executable = target.join("systemd/lib/systemd/systemd");
        fs::remove_file(&executable).unwrap();
        fs::create_dir_all(custom_store.join("manager/bin")).unwrap();
        fs::write(custom_store.join("manager/bin/systemd"), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(
            custom_store.join("manager/bin/systemd"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        symlink("/nix/store/manager/bin/systemd", executable).unwrap();

        let alias_parent = temp.path().join("alias");
        symlink(&real_parent, &alias_parent).unwrap();
        let mounted_store = alias_parent.join("custom-store");

        validate_system(
            Path::new("/nix/store/gen-1"),
            Path::new("/nix/store"),
            &mounted_store,
        )
        .unwrap();
    }

    #[test]
    fn broken_older_generation_is_skipped_and_privileges_checked() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp.path().join("store");
        let profiles = temp.path().join("profiles");
        fs::create_dir(&profiles).unwrap();
        for n in [1, 2, 4] {
            let target = system(&store, &format!("system-{n}"), true);
            symlink(target, profiles.join(format!("root-{n}-link"))).unwrap();
        }
        // Dangling generation 3 must not hide valid generation 2 or 4.
        symlink(store.join("missing-3"), profiles.join("root-3-link")).unwrap();
        symlink("root-4-link", profiles.join("root")).unwrap();

        let selected = entries(&profiles.join("root"), &store).unwrap();
        assert_eq!(
            selected.iter().map(|e| e.number).collect::<Vec<_>>(),
            vec![4, 2, 1]
        );

        check_boot_privileges(1, 0).unwrap();
        assert!(check_boot_privileges(2, 0).is_err());
        assert!(check_boot_privileges(1, 1000).is_err());
    }
}

//! Password-authenticated console login for root recovery and `--user NAME|UID`.
//!
//! Does not read `/etc/passwd` or `/etc/group`: built-in account names, UIDs,
//! primary GIDs, homes, and supplementary GIDs matching the reference examples
//! `examples/etc/nixos/configuration.nix` and `examples/bin/setup-deb` are
//! embedded here, and arbitrary numeric UIDs are accepted directly (`uid == gid`).
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Distinguish a missing published recovery key (setup incomplete) from an
/// authentication failure: a console without /z/initos/c.age can never
/// authenticate and must not loop on a generic failure message.
fn rescue_console_available(c_age: &Path) -> Result<()> {
    if c_age.is_file() {
        return Ok(());
    }
    Err(format!(
        "{} not found: STATE setup incomplete; reboot to retry signed provisioning from the verified initrd (this is not an authentication failure)",
        c_age.display()
    )
    .into())
}

/// console-login arguments: an optional `--user NAME|UID` selects the distro
/// normal-user console. An all-digits value is a numeric UID, anything else
/// a literal account name. No argument keeps the canonical root recovery
/// console used by the locked-state PID1 rescue manifest and its tests.
#[derive(Debug, PartialEq)]
pub(crate) struct ConsoleLoginArgs {
    user: Option<String>,
}

/// Literal-name parsing only: the user name comes from the caller's CLI
/// (the unit), never from registry or runtime data. `--user` without a
/// value and unknown arguments are hard errors — the supervisor restarts.
pub(crate) fn parse_console_login_args(args: &[String]) -> Result<ConsoleLoginArgs> {
    let mut it = args.iter();
    let mut user = None;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--user" => {
                if user.is_some() {
                    return Err("console-login: --user specified more than once".into());
                }
                let name = it.next().ok_or("console-login: --user requires a user name")?;
                if name.is_empty() || name.starts_with('-') {
                    return Err(format!("console-login: invalid --user value: {name}").into());
                }
                user = Some(name.clone());
            }
            other => return Err(format!("console-login: unknown argument: {other}").into()),
        }
    }
    Ok(ConsoleLoginArgs { user })
}

pub(crate) struct UserRecord {
    name: String,
    uid: u32,
    gid: u32,
    home: String,
    groups: Vec<u32>,
}

struct BuiltinAccount {
    name: &'static str,
    uid: u32,
    gid: u32,
    home: &'static str,
    extra_gids: &'static [u32],
}

/// Built-in identities matching the optional reference examples
/// `examples/etc/nixos/configuration.nix` (NixOS `ids.nix`: wheel=1, audio=17,
/// video=26, networkmanager=57, users=100, input=174, render=303) and
/// `examples/bin/setup-deb`.
const BUILTIN_ACCOUNTS: &[BuiltinAccount] = &[
    BuiltinAccount {
        name: "root",
        uid: 0,
        gid: 0,
        home: "/root",
        extra_gids: &[],
    },
    BuiltinAccount {
        name: "ssh-mesh",
        uid: 150,
        gid: 150,
        home: "/home/ssh-mesh",
        extra_gids: &[],
    },
    BuiltinAccount {
        name: "system",
        uid: 1000,
        gid: 1000,
        home: "/home/system",
        extra_gids: &[17, 26, 57, 100, 174, 303],
    },
    BuiltinAccount {
        name: "shell",
        uid: 2000,
        gid: 2000,
        home: "/home/shell",
        extra_gids: &[],
    },
    BuiltinAccount {
        name: "admin",
        uid: 2900,
        gid: 2900,
        home: "/home/admin",
        extra_gids: &[],
    },
    BuiltinAccount {
        name: "build",
        uid: 1005,
        gid: 1005,
        home: "/home/build",
        extra_gids: &[],
    },
    BuiltinAccount {
        name: "net",
        uid: 1006,
        gid: 1006,
        home: "/home/net",
        extra_gids: &[],
    },
    BuiltinAccount {
        name: "llama",
        uid: 1007,
        gid: 1007,
        home: "/home/llama",
        extra_gids: &[],
    },
    BuiltinAccount {
        name: "restic",
        uid: 2901,
        gid: 2901,
        home: "/home/backup",
        extra_gids: &[],
    },
];

fn build_groups(gid: u32, extra: &[u32]) -> Vec<u32> {
    let mut groups = Vec::with_capacity(1 + extra.len());
    groups.push(gid);
    groups.extend_from_slice(extra);
    groups.sort_unstable();
    groups.dedup();
    groups
}

impl BuiltinAccount {
    fn to_record(&self) -> UserRecord {
        UserRecord {
            name: self.name.to_string(),
            uid: self.uid,
            gid: self.gid,
            home: self.home.to_string(),
            groups: build_groups(self.gid, self.extra_gids),
        }
    }
}

/// Resolve a user by built-in account name or numeric UID without reading
/// `/etc/passwd` or `/etc/group`. Called only AFTER age authentication
/// succeeds. An all-digits value parses as `u32`: if it matches a built-in
/// account, that account's name, home, primary GID, and supplementary GIDs are
/// used; otherwise an unprivileged `UserRecord` with `uid == gid` and
/// `/home/<uid>` is constructed directly (never falling back to root). Non-digit
/// values must match `BUILTIN_ACCOUNTS`.
fn resolve_user(value: &str) -> Result<UserRecord> {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        let uid: u32 = value
            .parse()
            .map_err(|_| format!("console-login: --user {value}: not a valid UID"))?;
        if let Some(account) = BUILTIN_ACCOUNTS.iter().find(|a| a.uid == uid) {
            return Ok(account.to_record());
        }
        return Ok(UserRecord {
            name: uid.to_string(),
            uid,
            gid: uid,
            home: format!("/home/{uid}"),
            groups: vec![uid],
        });
    }
    BUILTIN_ACCOUNTS
        .iter()
        .find(|a| a.name == value)
        .map(BuiltinAccount::to_record)
        .ok_or_else(|| {
            format!(
                "console-login: unknown built-in user {value} (use a numeric UID or one of the built-in accounts; /etc/passwd is not read; no root fallback)"
            )
            .into()
        })
}

/// Identity switching, split from the libc calls so the drop ORDER is
/// unit-testable with a fake backend: ambient caps cleared, then
/// supplementary groups (root still required), then gid, then uid — the
/// last call is irreversible and must never run before the others succeed.
trait IdentitySwitch {
    fn clear_ambient_caps(&mut self) -> Result<()>;
    fn setgroups(&mut self, gids: &[u32]) -> Result<()>;
    fn setgid(&mut self, gid: u32) -> Result<()>;
    fn setuid(&mut self, uid: u32) -> Result<()>;
}

struct OsIdentity;

impl IdentitySwitch for OsIdentity {
    fn clear_ambient_caps(&mut self) -> Result<()> {
        // PR_CAP_AMBIENT / PR_CAP_AMBIENT_CLEARALL via prctl: no libcap
        // dependency. Kernels without ambient caps return EINVAL/ENOSYS —
        // nothing to clear, that is success.
        let rc = unsafe {
            libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL,
                0,
                0,
                0,
            )
        };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) => Ok(()),
                _ => Err(error.into()),
            }
        } else {
            Ok(())
        }
    }

    fn setgroups(&mut self, gids: &[u32]) -> Result<()> {
        if unsafe { libc::setgroups(gids.len() as _, gids.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    fn setgid(&mut self, gid: u32) -> Result<()> {
        // setres(all three): no saved gid stays behind.
        if unsafe { libc::setresgid(gid, gid, gid) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    fn setuid(&mut self, uid: u32) -> Result<()> {
        // setres(all three): the real, effective and saved uid all become
        // the target — no saved-UID root remains. Capabilities are cleared
        // (PR_SET_KEEPCAPS is never set), so the shell execs as a plain
        // user. PR_SET_NO_NEW_PRIVS is deliberately NOT set: the normal
        // user keeps working sudo.
        if unsafe { libc::setresuid(uid, uid, uid) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}

fn apply_identity(identity: &mut dyn IdentitySwitch, record: &UserRecord) -> Result<()> {
    identity.clear_ambient_caps()?;
    identity.setgroups(&record.groups)?;
    identity.setgid(record.gid)?;
    // Last and permanent.
    identity.setuid(record.uid)
}

fn user_runtime_path(record: &UserRecord) -> String {
    format!("/run/user/{}", record.uid)
}

/// Use directory descriptors without following symlinks for root-side setup.
/// Parent permissions belong to the administrator; existing state is never changed.
fn prepare_user_runtime(run: &Path, record: &UserRecord) -> Result<()> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn child(parent: &File, name: &std::ffi::CStr, mode: u32) -> Result<(File, bool)> {
        let created = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), mode) } == 0;
        if !created {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok((unsafe { File::from_raw_fd(fd) }, created))
    }

    let run_path = run;
    let run = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(run)?;
    let (users, users_created) = child(&run, c"user", 0o755)?;
    if users_created {
        users.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    let name = CString::new(record.uid.to_string())?;
    let (runtime, created) = child(&users, &name, 0o700)?;
    if created {
        runtime.set_permissions(fs::Permissions::from_mode(0o700))?;
        if unsafe { libc::fchown(runtime.as_raw_fd(), record.uid, record.gid) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    let meta = runtime.metadata()?;
    if meta.uid() != record.uid || meta.gid() != record.gid || meta.mode() & 0o7777 != 0o700 {
        return Err(format!(
            "console-login: insecure user runtime directory {}: mode {:04o}, owner {}:{}",
            run_path.join("user").join(record.uid.to_string()).display(),
            meta.mode() & 0o7777,
            meta.uid(),
            meta.gid()
        )
        .into());
    }
    Ok(())
}

fn busybox_bin_dir_in(root: &Path) -> &'static str {
    if root.join("mnt/initos/opt/busybox/bin/sh").exists() {
        "/mnt/initos/opt/busybox/bin"
    } else {
        "/opt/busybox/bin"
    }
}

fn busybox_bin_dir() -> &'static str {
    busybox_bin_dir_in(Path::new("/"))
}

/// Interactive shell environment for the dropped user: HOME/USER/LOGNAME
/// from the resolved user record, busybox first in PATH, and the inherited (Nix
/// profile) bins preserved only when PATH was already set.
fn user_shell_env(record: &UserRecord, inherited_path: Option<&str>) -> Vec<(String, String)> {
    user_shell_env_with_busybox(record, inherited_path, busybox_bin_dir())
}

fn user_shell_env_with_busybox(
    record: &UserRecord,
    inherited_path: Option<&str>,
    busybox_dir: &str,
) -> Vec<(String, String)> {
    let path = match inherited_path {
        Some(p) if !p.is_empty() => format!("{busybox_dir}:{p}"),
        _ => busybox_dir.to_string(),
    };
    vec![
        ("HOME".to_string(), record.home.clone()),
        ("USER".to_string(), record.name.clone()),
        ("LOGNAME".to_string(), record.name.clone()),
        ("SHELL".to_string(), format!("{busybox_dir}/sh")),
        ("PATH".to_string(), path),
        ("PWD".to_string(), record.home.clone()),
        ("TERM".to_string(), "linux".to_string()),
    ]
}

/// Only physical console children use this environment; SSH retains its
/// negotiated terminal. Root recovery deliberately keeps its existing cwd.
fn console_shell_command() -> std::process::Command {
    let mut command = std::process::Command::new(format!("{}/sh", busybox_bin_dir()));
    command.arg("-i").env("TERM", "linux");
    for var in [
        "KEY",
        "FSCRYPT_KEY",
        "INITOS_SECRET",
        "ID",
        "KEY_FILE",
        "INITOS_PUB_KEY",
        "ENV",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
    ] {
        command.env_remove(var);
    }
    command
}

/// Called only after the permanent identity drop. Test the actual chdir, not
/// root's view of home permissions. An unusable home is session setup failure,
/// not authentication failure; never retain the authenticator's cwd or HOME.
fn prepare_user_home(record: &mut UserRecord) -> Result<()> {
    let entered = if Path::new(&record.home).is_absolute() {
        std::env::set_current_dir(&record.home)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "user home is not absolute",
        ))
    };
    if let Err(error) = entered {
        eprintln!("console-login: warning: cannot enter home: {error}; using / for cwd and HOME");
        std::env::set_current_dir("/")?;
        record.home = "/".to_string();
    }
    Ok(())
}

fn configure_user_shell_with_cwd(
    command: &mut std::process::Command,
    record: &UserRecord,
    inherited_path: Option<&str>,
    runtime_setup: Result<()>,
    set_cwd: bool,
) -> Result<()> {
    if !Path::new(&record.home).is_absolute() {
        return Err("console-login: user home must be absolute (no root fallback)".into());
    }
    // BusyBox ash needs -l as well as -i to read /etc/profile and ~/.profile.
    // This only configures the normal-user command after apply_identity;
    // profile code therefore never executes with the authenticator's root
    // credentials. Keep the root recovery shell non-login.
    command.arg("-l");
    if set_cwd {
        command.current_dir(&record.home);
    }
    command.envs(user_shell_env(record, inherited_path));
    // Runtime setup is optional for an authenticated login, but an inherited
    // path is never trusted and "/" is not a usable fallback.
    command.env_remove("XDG_RUNTIME_DIR");
    match runtime_setup {
        Ok(()) => {
            command.env("XDG_RUNTIME_DIR", user_runtime_path(record));
        }
        Err(error) => eprintln!(
            "console-login: warning: runtime setup failed: {error}; continuing without XDG_RUNTIME_DIR"
        ),
    }
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
fn configure_user_shell(
    command: &mut std::process::Command,
    record: &UserRecord,
    inherited_path: Option<&str>,
    runtime_setup: Result<()>,
) -> Result<()> {
    configure_user_shell_with_cwd(command, record, inherited_path, runtime_setup, true)
}

/// Authenticate by age decryption AND the candidate's kernel-derived fscrypt
/// identifier matching actual provisioned STATE, never by unlocked status alone.
/// No shell is constructed before authentication succeeds.
///
/// Without arguments: canonical root recovery console (PID1 locked-state
/// rescue; unchanged cwd, TERM=linux). With `--user NAME|UID`:
/// after root-side authentication the identity is dropped to the resolved
/// account (built-in table or all-digits UID) — supplementary groups, gid,
/// then all-three-ids uid — before the busybox login shell execs with that
/// user's HOME/PWD/USER/LOGNAME and home cwd (or / if unavailable).
/// The password never enters env, argv or logs;
/// the child retains no root capabilities or saved uid.

/// mesh-init children inherit journal pipes, not a controlling terminal.
/// Acquire an unowned console in a private session; never force-steal it.
fn acquire_console_terminal(console: &File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let sid = unsafe { libc::getsid(0) };
    if unsafe { libc::tcgetsid(console.as_raw_fd()) } == sid {
        return Ok(());
    }
    if sid != unsafe { libc::getpid() } && unsafe { libc::setsid() } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::ioctl(console.as_raw_fd(), libc::TIOCSCTTY, 0) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn console_login_args(args: &[String]) -> Result<()> {
    console_login(args, false)
}

pub fn recovery_shell() -> Result<()> {
    if std::process::id() != 1 {
        return Err("recovery shell requires PID 1".into());
    }
    console_login(&[], true)
}

fn console_login(args: &[String], recovery_shell: bool) -> Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let parsed = parse_console_login_args(args)?;
    // Preserve a caller's controlling terminal (e.g. an explicit debug login).
    // Otherwise use the physical console, not mesh-init's journal pipes.
    let console = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open("/dev/tty")
        .or_else(|error| match error.raw_os_error() {
            Some(libc::ENXIO | libc::ENODEV | libc::ENOENT) => OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open("/dev/console"),
            _ => Err(error),
        })?;
    acquire_console_terminal(&console)?;
    for fd in 0..=2 {
        if unsafe { libc::dup2(console.as_raw_fd(), fd) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    rescue_console_available(Path::new("/z/initos/c.age"))?;
    loop {
        let mut password = match crate::cmd::read_secret("Unlock password: ") {
            Ok(password) => password,
            Err(error) if error.downcast_ref::<crate::cmd::SecretEof>().is_some() => {
                return Err("console closed or empty password".into());
            }
            Err(error) => return Err(error),
        };
        if password.is_empty() {
            continue;
        }
        // exec(2) never returns on success, so Ok(Ok(())) is unreachable:
        // Ok(Err(..)) is a post-authentication failure (identity drop or
        // exec), the outer Err is the pre-authentication age failure.
        let outcome = crate::state::authenticated(Path::new("/z/initos/c.age"), &password, || {
            type ClosureResult = std::result::Result<(), Box<dyn std::error::Error>>;
            let spawn = |message: &str| -> ClosureResult {
                eprintln!("{message}");
                let mut command = console_shell_command();
                if recovery_shell {
                    command.env("ENV", "/opt/initos/share/recovery-shell.sh");
                }
                // exec(2) only returns on failure: success replaces the image.
                let error = command.exec();
                Err(error.into())
            };
            match parsed.user.as_deref() {
                None => spawn("Authenticated rescue console"),
                Some(name) => {
                    let mut record = resolve_user(name)?;
                    let runtime_setup = prepare_user_runtime(Path::new("/run"), &record);
                    let mut identity = OsIdentity;
                    apply_identity(&mut identity, &record)?;
                    prepare_user_home(&mut record)?;
                    let mut command = console_shell_command();
                    configure_user_shell_with_cwd(
                        &mut command,
                        &record,
                        std::env::var("PATH").ok().as_deref(),
                        runtime_setup,
                        false,
                    )?;
                    eprintln!("Authenticated console ({} uid={})", record.name, record.uid);
                    // exec(2) only returns on failure: success replaces the image.
                    let error = command.exec();
                    Err(error.into())
                }
            }
        });
        crate::cmd::zeroize_string(&mut password);
        match outcome {
            Ok(Ok(())) => unreachable!("exec never returns on success"),
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                eprintln!("Authentication failed");
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_terminal_acquires_ctty_for_journal_child() {
        use std::os::fd::{AsRawFd, FromRawFd};
        const CHILD: &str = "INITOS_TEST_CONSOLE_TERMINAL";
        if let Some(mode) = std::env::var_os(CHILD) {
            let terminal = File::open("/proc/self/fd/0").unwrap();
            if mode == "contended" {
                assert!(unsafe { libc::setsid() } >= 0);
                assert_eq!(
                    acquire_console_terminal(&terminal)
                        .unwrap_err()
                        .raw_os_error(),
                    Some(libc::EPERM)
                );
                return;
            }
            acquire_console_terminal(&terminal).unwrap();
            let sid = unsafe { libc::getsid(0) };
            assert_eq!(sid, unsafe { libc::getpid() });
            assert_eq!(unsafe { libc::tcgetsid(terminal.as_raw_fd()) }, sid);
            assert_eq!(
                unsafe { libc::tcgetpgrp(terminal.as_raw_fd()) },
                unsafe { libc::getpgrp() }
            );
            // Already-owned terminals are preserved, including repeat setup.
            acquire_console_terminal(&terminal).unwrap();
            File::open("/dev/tty").unwrap();
            let contender = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "login::tests::console_terminal_acquires_ctty_for_journal_child",
                    "--nocapture",
                ])
                .env(CHILD, "contended")
                .stdin(terminal.try_clone().unwrap())
                .output()
                .unwrap();
            assert!(
                contender.status.success(),
                "{}",
                String::from_utf8_lossy(&contender.stderr)
            );
            assert_eq!(unsafe { libc::tcgetsid(terminal.as_raw_fd()) }, sid);
            return;
        }
        let (mut master, mut slave) = (-1, -1);
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        let _master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "login::tests::console_terminal_acquires_ctty_for_journal_child",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdin(slave)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[derive(Default)]
    struct FakeIdentity {
        log: Vec<&'static str>,
        groups: Vec<u32>,
        fail_at: Option<&'static str>,
    }

    impl FakeIdentity {
        fn step(&mut self, name: &'static str) -> Result<()> {
            if self.fail_at == Some(name) {
                return Err(format!("{name} failed").into());
            }
            self.log.push(name);
            Ok(())
        }
    }

    impl IdentitySwitch for FakeIdentity {
        fn clear_ambient_caps(&mut self) -> Result<()> {
            self.step("clear_ambient_caps")
        }
        fn setgroups(&mut self, gids: &[u32]) -> Result<()> {
            self.groups = gids.to_vec();
            self.step("setgroups")
        }
        fn setgid(&mut self, _gid: u32) -> Result<()> {
            self.step("setgid")
        }
        fn setuid(&mut self, _uid: u32) -> Result<()> {
            self.step("setuid")
        }
    }

    fn user_record() -> UserRecord {
        UserRecord {
            name: "system".to_string(),
            uid: 1000,
            gid: 1000,
            home: "/home/system".to_string(),
            groups: vec![17, 26, 57, 100, 174, 303, 1000],
        }
    }

    #[test]
    fn console_login_parses_optional_user_literally() {
        assert_eq!(
            parse_console_login_args(&[]).unwrap(),
            ConsoleLoginArgs { user: None },
            "no args keep the canonical root recovery console"
        );
        let system = "system".to_string();
        assert_eq!(
            parse_console_login_args(&["--user".to_string(), system.clone()]).unwrap(),
            ConsoleLoginArgs {
                user: Some(system.clone())
            }
        );
        // `--user` without a value, an option-looking value, and unknown
        // arguments are errors — the supervisor restarts, no default user.
        assert!(parse_console_login_args(&["--user".to_string()]).is_err());
        assert!(parse_console_login_args(&["--user".to_string(), "--root".to_string()]).is_err());
        assert!(parse_console_login_args(&["--user".to_string(), "-x".to_string()]).is_err());
        assert!(parse_console_login_args(&["--user".to_string(), "".to_string()]).is_err());
        assert!(parse_console_login_args(&[
            "--user".to_string(),
            "system".to_string(),
            "--user".to_string(),
            "ui".to_string()
        ])
        .is_err());
        assert!(parse_console_login_args(&["nowhere".to_string()]).is_err());

        let record = user_record();
        let mut command = console_shell_command();
        configure_user_shell_with_cwd(&mut command, &record, None, Ok(()), false).unwrap();
        assert_eq!(command.get_current_dir(), None);
        assert!(command
            .get_envs()
            .any(|(k, v)| k == "HOME" && v == Some(std::ffi::OsStr::new("/home/system"))));
        let mut bad_record = user_record();
        bad_record.home = "relative".to_string();
        assert!(
            configure_user_shell_with_cwd(&mut command, &bad_record, None, Ok(()), false).is_err()
        );
    }


    #[test]
    fn console_login_parses_numeric_uid_as_user_value() {
        // All digits pass through verbatim: UID resolution happens after
        // authentication, the parse never interprets the value.
        assert_eq!(
            parse_console_login_args(&["--user".to_string(), "1000".to_string()]).unwrap(),
            ConsoleLoginArgs {
                user: Some("1000".to_string())
            }
        );
    }

    #[test]
    fn console_login_numeric_uid_resolves_without_etc_passwd() {
        // An overflowing all-digits value is a hard error: no name-lookup
        // fallback, no partial numeric interpretation.
        assert!(resolve_user("99999999999999999999").is_err());
        assert!(resolve_user("nonexistent").is_err());
        assert!(resolve_user("").is_err());

        let root = resolve_user("0").unwrap();
        assert_eq!(root.uid, 0);
        assert_eq!(root.gid, 0);
        assert_eq!(root.name, "root");
        assert_eq!(root.home, "/root");
        assert_eq!(root.groups, vec![0]);

        let by_uid = resolve_user("1000").unwrap();
        let by_name = resolve_user("system").unwrap();
        for rec in [&by_uid, &by_name] {
            assert_eq!(rec.name, "system");
            assert_eq!(rec.uid, 1000);
            assert_eq!(rec.gid, 1000);
            assert_eq!(rec.home, "/home/system");
            assert_eq!(rec.groups, vec![17, 26, 57, 100, 174, 303, 1000]);
        }

        for (name, id) in [("shell", 2000), ("admin", 2900), ("restic", 2901)] {
            let account = resolve_user(name).unwrap();
            assert_eq!((account.uid, account.gid), (id, id));
            assert_eq!(account.groups, vec![id]);
            assert_eq!(resolve_user(&id.to_string()).unwrap().name, name);
        }

        let custom = resolve_user("2345").unwrap();
        assert_eq!(custom.name, "2345");
        assert_eq!(custom.uid, 2345);
        assert_eq!(custom.gid, 2345);
        assert_eq!(custom.home, "/home/2345");
        assert_eq!(custom.groups, vec![2345]);
    }

    #[test]
    fn identity_drop_is_ordered_and_irreversible_step_is_last() {
        let record = user_record();
        let mut identity = FakeIdentity::default();
        apply_identity(&mut identity, &record).unwrap();
        assert_eq!(
            identity.log,
            vec!["clear_ambient_caps", "setgroups", "setgid", "setuid"],
            "supplementary groups need root; uid drop must come last"
        );
        assert_eq!(identity.groups, record.groups);

        // A failing earlier step must never reach the permanent uid drop.
        let mut identity = FakeIdentity {
            fail_at: Some("setgroups"),
            ..Default::default()
        };
        assert!(apply_identity(&mut identity, &record).is_err());
        assert_eq!(identity.log, vec!["clear_ambient_caps"]);
        assert!(!identity.log.contains(&"setuid"));

        let mut identity = FakeIdentity {
            fail_at: Some("setgid"),
            ..Default::default()
        };
        assert!(apply_identity(&mut identity, &record).is_err());
        assert!(!identity.log.contains(&"setuid"));
    }

    #[test]
    fn user_shell_environment_is_predictable() {
        let record = user_record();
        let expected_bin = busybox_bin_dir();
        let env = user_shell_env(&record, Some("/run/current-system/sw/bin"));
        let get = |name: &str| {
            env.iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
                .unwrap()
        };
        assert_eq!(get("HOME"), "/home/system");
        assert_eq!(get("PWD"), "/home/system");
        assert_eq!(get("TERM"), "linux");
        assert_eq!(get("USER"), "system");
        assert_eq!(get("LOGNAME"), "system");
        assert_eq!(get("SHELL"), format!("{expected_bin}/sh"));
        assert_eq!(
            get("PATH"),
            format!("{expected_bin}:/run/current-system/sw/bin"),
            "busybox first, inherited bins only when PATH was set"
        );
        assert_eq!(user_shell_env(&record, None)[4].1, expected_bin);
        assert_eq!(user_shell_env(&record, Some(""))[4].1, expected_bin);
    }

    #[test]
    fn shell_env_prefers_mnt_initos_busybox_in_post_boot_roots() {
        let root = tempfile::tempdir().unwrap();
        let record = resolve_user("1000").unwrap();
        let standalone_dir = busybox_bin_dir_in(root.path());
        assert_eq!(standalone_dir, "/opt/busybox/bin");
        let standalone_env = user_shell_env_with_busybox(&record, Some("/bin"), standalone_dir);
        assert_eq!(standalone_env[3].1, "/opt/busybox/bin/sh");
        assert_eq!(standalone_env[4].1, "/opt/busybox/bin:/bin");

        let mnt_busybox = root.path().join("mnt/initos/opt/busybox/bin");
        fs::create_dir_all(&mnt_busybox).unwrap();
        fs::write(mnt_busybox.join("sh"), "").unwrap();

        let dir = busybox_bin_dir_in(root.path());
        assert_eq!(dir, "/mnt/initos/opt/busybox/bin");
        let env = user_shell_env_with_busybox(&record, Some("/run/current-system/sw/bin"), dir);
        let get = |name: &str| {
            env.iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
                .unwrap()
        };
        assert_eq!(get("SHELL"), "/mnt/initos/opt/busybox/bin/sh");
        assert_eq!(
            get("PATH"),
            "/mnt/initos/opt/busybox/bin:/run/current-system/sw/bin"
        );
    }

    #[test]
    #[ignore = "requires root for chroot and identity drop in a disposable subprocess"]
    fn identity_drop_applies_configured_supplementary_groups() {
        use std::os::unix::fs::PermissionsExt;
        const FIXTURE: &str = "INITOS_TEST_IDENTITY_ROOT";
        let record = resolve_user("1000").unwrap();
        if let Some(root) = std::env::var_os(FIXTURE) {
            // Only the subprocess changes root/credentials; no host account
            // database or test-runner identity is ever modified.
            let root = std::ffi::CString::new(root.as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::chroot(root.as_ptr()) }, 0);
            std::env::set_current_dir("/").unwrap();
            apply_identity(&mut OsIdentity, &record).unwrap();
            assert_eq!(unsafe { libc::getuid() }, 1000);
            assert_eq!(unsafe { libc::getgid() }, 1000);
            let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
            assert!(count >= 0);
            let mut groups = vec![0; count as usize];
            assert_eq!(
                unsafe { libc::getgroups(count, groups.as_mut_ptr()) },
                count
            );
            groups.sort_unstable();
            assert_eq!(groups, vec![17, 26, 57, 100, 174, 303, 1000]);
            return;
        }
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let fixture = tempfile::tempdir().unwrap();
        // Empty /etc proves apply_identity never reads /etc/passwd or /etc/group.
        fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir(fixture.path().join("etc")).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "login::tests::identity_drop_applies_configured_supplementary_groups",
                "--ignored",
                "--test-threads=1",
            ])
            .env(FIXTURE, fixture.path())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    #[ignore = "requires root (a root-mapped user namespace suffices)"]
    fn user_runtime_creates_missing_directories_before_shell_setup() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let run = tempfile::tempdir().unwrap();
        let mut record = user_record();
        record.uid = 0;
        record.gid = 0;
        prepare_user_runtime(run.path(), &record).unwrap();
        let path = run.path().join("user/0");
        assert_eq!(
            fs::metadata(run.path().join("user")).unwrap().mode() & 0o7777,
            0o755
        );
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o700);
        fs::write(path.join("keep"), "session state").unwrap();
        prepare_user_runtime(run.path(), &record).unwrap();
        assert_eq!(
            fs::read_to_string(path.join("keep")).unwrap(),
            "session state"
        );
        fs::set_permissions(run.path().join("user"), fs::Permissions::from_mode(0o777)).unwrap();
        prepare_user_runtime(run.path(), &record).unwrap();
        assert_eq!(
            fs::metadata(run.path().join("user")).unwrap().mode() & 0o7777,
            0o777
        );
    }

    #[test]
    #[ignore = "requires root for runtime ownership setup in a temporary fixture"]
    fn user_runtime_is_private_and_preserves_existing_contents() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // Root-side setup (including chown) runs only in a disposable fixture.
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let run = tempfile::tempdir().unwrap();
        fs::set_permissions(run.path(), fs::Permissions::from_mode(0o1777)).unwrap();
        let users = run.path().join("user");
        fs::create_dir(&users).unwrap();
        fs::set_permissions(&users, fs::Permissions::from_mode(0o1777)).unwrap();
        // The administrator also controls parent ownership.
        use std::os::fd::AsRawFd;
        let parent = File::open(&users).unwrap();
        assert_eq!(unsafe { libc::fchown(parent.as_raw_fd(), 1234, 1234) }, 0);
        let record = user_record();
        prepare_user_runtime(run.path(), &record).unwrap();
        let runtime = run.path().join("user/1000");
        let meta = fs::symlink_metadata(&runtime).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.uid(), record.uid);
        assert_eq!(meta.gid(), record.gid);
        assert_eq!(meta.mode() & 0o7777, 0o700);
        fs::write(runtime.join("keep"), "logind/session state").unwrap();
        let runtime_setup = prepare_user_runtime(run.path(), &record);
        assert!(runtime_setup.is_ok());
        let mut command = console_shell_command();
        command.env("XDG_RUNTIME_DIR", "/untrusted/runtime");
        configure_user_shell(&mut command, &record, None, runtime_setup).unwrap();
        assert!(command.get_envs().any(|(key, value)| {
            key == "XDG_RUNTIME_DIR" && value == Some(std::ffi::OsStr::new("/run/user/1000"))
        }));
        assert_eq!(
            fs::read_to_string(runtime.join("keep")).unwrap(),
            "logind/session state"
        );
        assert_eq!(
            fs::metadata(run.path()).unwrap().mode() & 0o7777,
            0o1777
        );
        let meta = fs::metadata(&users).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o1777);
        assert_eq!((meta.uid(), meta.gid()), (1234, 1234));
    }

    #[test]
    #[ignore = "requires root for runtime ownership setup in a temporary fixture"]
    fn user_runtime_rejects_invalid_entries_and_parents() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let record = user_record();
        for kind in [
            "file",
            "symlink",
            "mode",
            "owner",
            "gid",
            "parent-link",
            "run-link",
        ] {
            let fixture = tempfile::tempdir().unwrap();
            let run = fixture.path().join("run");
            fs::create_dir(&run).unwrap();
            let users = run.join("user");
            fs::create_dir(&users).unwrap();
            let runtime = users.join("1000");
            match kind {
                "file" => fs::write(&runtime, "keep").unwrap(),
                "symlink" => symlink(fixture.path(), &runtime).unwrap(),
                "mode" | "gid" => {
                    prepare_user_runtime(&run, &record).unwrap();
                    if kind == "mode" {
                        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
                    } else {
                        use std::os::fd::AsRawFd;
                        let dir = File::open(&runtime).unwrap();
                        assert_eq!(
                            unsafe { libc::fchown(dir.as_raw_fd(), record.uid, record.gid + 1) },
                            0
                        );
                    }
                }
                "owner" => fs::create_dir(&runtime).unwrap(),
                "parent-link" => {
                    fs::remove_dir(&users).unwrap();
                    symlink(fixture.path(), &users).unwrap();
                }
                "run-link" => {
                    fs::remove_dir(&users).unwrap();
                    fs::remove_dir(&run).unwrap();
                    symlink(fixture.path(), &run).unwrap();
                }
                _ => unreachable!(),
            }
            let before = fs::symlink_metadata(&runtime)
                .ok()
                .map(|meta| (meta.uid(), meta.gid(), meta.mode()));
            assert!(prepare_user_runtime(&run, &record).is_err(), "{kind}");
            let after = fs::symlink_metadata(&runtime)
                .ok()
                .map(|meta| (meta.uid(), meta.gid(), meta.mode()));
            assert_eq!(after, before, "{kind}: existing entries must not be changed");
        }
    }

    #[test]
    fn user_runtime_rejects_symlink_without_changing_target() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
        let run = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        fs::set_permissions(target.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let before = fs::metadata(target.path()).unwrap();
        fs::create_dir(run.path().join("user")).unwrap();
        symlink(target.path(), run.path().join("user/1000")).unwrap();
        assert!(prepare_user_runtime(run.path(), &user_record()).is_err());
        let after = fs::metadata(target.path()).unwrap();
        assert_eq!(
            (after.uid(), after.gid(), after.mode()),
            (before.uid(), before.gid(), before.mode())
        );
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    }

    #[test]
    fn user_shell_continues_without_runtime_after_symlink_parent_failure() {
        use std::os::unix::fs::symlink;
        let run = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        symlink(target.path(), run.path().join("user")).unwrap();
        let record = user_record();
        let runtime_setup = prepare_user_runtime(run.path(), &record);
        assert!(runtime_setup.is_err());
        let mut command = console_shell_command();
        command.env("XDG_RUNTIME_DIR", "/untrusted/runtime");
        configure_user_shell(&mut command, &record, None, runtime_setup).unwrap();
        assert!(
            command
                .get_envs()
                .any(|(key, value)| { key == "XDG_RUNTIME_DIR" && value.is_none() }),
            "inherited runtime must be explicitly removed, not replaced with /"
        );
        assert_eq!(command.get_current_dir(), Some(Path::new(&record.home)));
        assert_eq!(command.get_args().collect::<Vec<_>>(), vec!["-i", "-l"]);
        assert!(command.get_envs().any(|(key, value)| {
            key == "USER" && value == Some(std::ffi::OsStr::new(&record.name))
        }));
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    }

    #[test]
    fn physical_console_shell_sets_term_and_scrubs_secrets_and_loader_env() {
        let command = console_shell_command();
        assert_eq!(command.get_current_dir(), None);
        assert_eq!(command.get_args().collect::<Vec<_>>(), vec!["-i"]);
        assert!(command.get_envs().any(|(key, value)| {
            key == "TERM" && value == Some(std::ffi::OsStr::new("linux"))
        }));
        for var in [
            "KEY",
            "FSCRYPT_KEY",
            "INITOS_SECRET",
            "ID",
            "KEY_FILE",
            "INITOS_PUB_KEY",
            "ENV",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
        ] {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == var && value.is_none()),
                "{var} must be explicitly removed"
            );
        }
    }

    #[test]
    fn runtime_user_parent_gets_0755_under_restrictive_umask() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD_RUN: &str = "INITOS_TEST_LOGIN_UMASK_RUN";
        if let Ok(run_dir) = std::env::var(CHILD_RUN) {
            unsafe { libc::umask(0o077) };
            let mut record = user_record();
            record.uid = unsafe { libc::geteuid() };
            record.gid = unsafe { libc::getegid() };
            prepare_user_runtime(Path::new(&run_dir), &record).unwrap();
            let users_mode = fs::metadata(Path::new(&run_dir).join("user"))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777;
            assert_eq!(users_mode, 0o755);
            return;
        }
        let run = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "login::tests::runtime_user_parent_gets_0755_under_restrictive_umask",
                "--nocapture",
            ])
            .env(CHILD_RUN, run.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn resolve_test_sh() -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin_sh = std::path::PathBuf::from("/bin/sh");
        if bin_sh
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            return bin_sh;
        }
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                let candidate = dir.join("sh");
                if candidate
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                {
                    return candidate;
                }
            }
        }
        bin_sh
    }

    #[test]
    fn user_home_setup_preserves_identity_and_falls_back_to_root_directory() {
        use std::os::unix::fs::PermissionsExt;
        const HOME: &str = "INITOS_TEST_LOGIN_HOME";
        const EXPECTED: &str = "INITOS_TEST_LOGIN_EXPECTED_HOME";
        if let Ok(home) = std::env::var(HOME) {
            // Only the subprocess changes cwd/credentials; never the parallel
            // test runner. Root must exercise permission checks as a plain user.
            if unsafe { libc::geteuid() } == 0 {
                assert_eq!(unsafe { libc::setgroups(0, std::ptr::null()) }, 0);
                assert_eq!(unsafe { libc::setresgid(65534, 65534, 65534) }, 0);
                assert_eq!(unsafe { libc::setresuid(65534, 65534, 65534) }, 0);
            }
            let uid = unsafe { libc::geteuid() };
            let gid = unsafe { libc::getegid() };
            let mut record = user_record();
            record.uid = uid;
            record.gid = gid;
            record.home = home;
            prepare_user_home(&mut record).unwrap();
            let expected = std::env::var(EXPECTED).unwrap();
            assert_eq!(record.home, expected);
            assert_eq!(std::env::current_dir().unwrap(), Path::new(&expected));
            assert_eq!(unsafe { libc::geteuid() }, uid);
            assert_eq!(unsafe { libc::getegid() }, gid);
            let mut configured = console_shell_command();
            configure_user_shell(&mut configured, &record, None, Ok(())).unwrap();
            for key in ["HOME", "PWD"] {
                assert!(configured.get_envs().any(|(name, value)| {
                    name == key && value == Some(std::ffi::OsStr::new(&expected))
                }));
            }
            // The real shell must still launch under those same credentials.
            let output = std::process::Command::new(resolve_test_sh())
                .current_dir(".")
                .env_clear()
                .envs(user_shell_env(&record, None))
                .args(["-c", "printf '%s\\n' \"$HOME\" \"$PWD\"; pwd -P"])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{expected}\n{expected}\n{expected}\n")
            );
            return;
        }

        let fixture = tempfile::tempdir().unwrap();
        fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let home = fixture.path().join("home");
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        let blocked = fixture.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
        let file = fixture.path().join("file");
        fs::write(&file, "").unwrap();
        for (home, expected) in [
            (home.clone(), home),
            (fixture.path().join("missing"), "/".into()),
            (blocked.clone(), "/".into()),
            (file, "/".into()),
            ("relative".into(), "/".into()),
            ("".into(), "/".into()),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "login::tests::user_home_setup_preserves_identity_and_falls_back_to_root_directory",
                    "--nocapture",
                ])
                .env(HOME, &home)
                .env(EXPECTED, &expected)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{home:?}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn user_shell_uses_user_home_for_actual_cwd_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = user_record();
        record.name = "another-user".to_string();
        record.home = dir.path().to_str().unwrap().to_string();
        // Run only the shell setup, not real credential changes in the test
        // runner. Identity-drop order is covered separately above.
        let sh = resolve_test_sh();
        let mut command = std::process::Command::new(&sh);
        command.env("XDG_RUNTIME_DIR", "/untrusted/runtime");
        configure_user_shell(&mut command, &record, None, Ok(())).unwrap();
        assert!(command.get_envs().any(|(key, value)| {
            key == "XDG_RUNTIME_DIR" && value == Some(std::ffi::OsStr::new("/run/user/1000"))
        }));
        assert_eq!(command.get_current_dir(), Some(dir.path()));
        assert_eq!(command.get_args().collect::<Vec<_>>(), vec!["-l"]);
        // Avoid reading the test runner's /etc/profile in this environment-only
        // check. Real login/profile behavior is tested in an isolated root below.
        let mut command = std::process::Command::new(&sh);
        command
            .current_dir(&record.home)
            .envs(user_shell_env(&record, None));
        let output = command
            .args(["-c", "printf '%s\\n' \"$TERM\" \"$HOME\" \"$PWD\" \"$USER\"; pwd -P"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let home = dir.path().canonicalize().unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("linux\n{0}\n{0}\nanother-user\n{0}\n", home.display())
        );

        record.home = dir.path().join("missing").to_str().unwrap().to_string();
        let mut command = std::process::Command::new(&sh);
        configure_user_shell(&mut command, &record, None, Ok(())).unwrap();
        assert!(command.arg("-c").arg("exit 0").status().is_err());
        record.home = "relative-home".to_string();
        assert!(configure_user_shell(&mut command, &record, None, Ok(())).is_err());
    }

    /// Requires bubblewrap/user namespaces and a static BusyBox binary.
    /// Run explicitly with INITOS_TEST_BUSYBOX=/path/to/busybox and --ignored.
    #[test]
    #[ignore = "requires bwrap, user namespaces and INITOS_TEST_BUSYBOX (static)"]
    fn busybox_user_login_sources_profiles_as_user_not_root_recovery() {
        use std::os::unix::fs::PermissionsExt;

        let busybox = std::env::var("INITOS_TEST_BUSYBOX")
            .expect("set INITOS_TEST_BUSYBOX to a static BusyBox binary");
        let bwrap = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("bwrap"))
            .find(|path| path.is_file())
            .expect("bwrap must be installed");
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
        for dir in ["etc", "home/system", "opt/busybox/bin", "dev", "proc"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        fs::copy(busybox, root.path().join("opt/busybox/bin/busybox")).unwrap();
        std::os::unix::fs::symlink("busybox", root.path().join("opt/busybox/bin/sh")).unwrap();
        fs::write(
            root.path().join("etc/profile"),
            "printf 'system-profile uid=%s gid=%s cwd=%s term=%s\\n' \
             \"$(/opt/busybox/bin/busybox id -u)\" \
             \"$(/opt/busybox/bin/busybox id -g)\" \"$PWD\" \"$TERM\"\n\
             export SYSTEM_PROFILE=loaded\n",
        )
        .unwrap();
        fs::write(
            root.path().join("home/system/.profile"),
            "printf 'user-profile system=%s\\n' \"$SYSTEM_PROFILE\"\n",
        )
        .unwrap();

        let record = user_record();
        for normal_user in [true, false] {
            let mut shell = console_shell_command();
            if normal_user {
                configure_user_shell(&mut shell, &record, None, Ok(())).unwrap();
            }
            // Execute the real command's argv/environment in an isolated fixture
            // root, with kernel-enforced non-root credentials before shell exec.
            // The production identity-drop order is covered by FakeIdentity.
            let mut sandbox = std::process::Command::new(&bwrap);
            sandbox.args([
                "--unshare-user",
                "--uid",
                "1000",
                "--gid",
                "100",
                "--ro-bind",
            ]);
            sandbox.arg(root.path()).arg("/");
            sandbox.args(["--dev", "/dev", "--proc", "/proc", "--chdir"]);
            sandbox.arg(shell.get_current_dir().unwrap_or(Path::new("/")));
            sandbox.arg(shell.get_program()).args(shell.get_args());
            sandbox.env_clear();
            for (key, value) in shell.get_envs() {
                if let Some(value) = value {
                    sandbox.env(key, value);
                }
            }
            let output = sandbox
                .args([
                    "-c",
                    "printf 'body home=%s cwd=%s term=%s\\n' \"$HOME\" \"$PWD\" \"$TERM\"",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            if normal_user {
                // Some BusyBox builds print an interactive welcome banner.
                assert!(
                    stdout.ends_with(
                        "system-profile uid=1000 gid=100 cwd=/home/system term=linux\n\
                         user-profile system=loaded\n\
                         body home=/home/system cwd=/home/system term=linux\n"
                    ),
                    "{stdout}"
                );
            } else {
                assert!(!stdout.contains("system-profile"), "{stdout}");
                assert!(!stdout.contains("user-profile"), "{stdout}");
                assert!(stdout.ends_with("body home= cwd=/ term=linux\n"), "{stdout}");
            }
        }
    }

    #[test]
    fn rescue_console_requires_a_published_recovery_key() {
        let dir = tempfile::tempdir().unwrap();
        let c_age = dir.path().join("c.age");
        assert!(rescue_console_available(&c_age).is_err());
        fs::write(&c_age, b"ciphertext").unwrap();
        rescue_console_available(&c_age).unwrap();
    }
}

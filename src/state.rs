//! Canonical STATE provisioning and password-authenticated rescue login.
//! Recovery ciphertext is durable before any encryption policy is installed.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn recover(path: &Path, password: &str) -> Result<Vec<u8>> {
    if password.is_empty() {
        return Err("password must not be empty".into());
    }
    let key = crate::boot::decrypt_age_with_key_file(path, password.as_bytes())?;
    if key.is_empty() {
        return Err("empty recovery key".into());
    }
    Ok(key)
}

fn retained_or_new(
    path: &Path,
    password: &str,
    generate: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    // Corrupt ciphertext or a wrong password is an error, never permission to
    // generate a replacement key.
    if path.try_exists()? {
        return recover(path, password);
    }
    let key = generate()?;
    save_recovery(path, password, &key)?;
    Ok(key)
}

fn authenticated_with<T>(
    path: &Path,
    password: &str,
    validate: impl FnOnce(&[u8]) -> Result<()>,
    action: impl FnOnce() -> T,
) -> Result<T> {
    let key = recover(path, password)?;
    validate(&key)?;
    Ok(action())
}

fn authenticated<T>(path: &Path, password: &str, action: impl FnOnce() -> T) -> Result<T> {
    authenticated_with(path, password, |key| authenticate_state_key(Path::new("/z/c"), key), action)
}

// Decryption only supplies a candidate. ADD_KEY accepts wrong keys too, so
// compare its kernel-derived v2 identifier even if TPM already unlocked c.
// Unlike unlock_existing, this must never install policy or create directories.
fn authenticate_state_key(c: &Path, key: &[u8]) -> Result<()> {
    let dir = c.to_str().ok_or("invalid STATE path")?;
    validate_state_key(
        key,
        crate::fscrypt::policy_identifier(dir)?,
        |padded| crate::fscrypt::add_key(dir, padded),
        |identifier| {
            crate::fscrypt::require_key_present(dir, identifier)?;
            // Exercise the actual encrypted directory, not a home/marker.
            for entry in fs::read_dir(c)? {
                entry?;
            }
            Ok(())
        },
    )
}

fn validate_state_key(
    key: &[u8],
    policy: Option<Vec<u8>>,
    add: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    unlocked: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<()> {
    let policy = policy.filter(|id| id.len() == 16)
        .ok_or("recovery authentication requires an existing fscrypt v2 policy")?;
    if key.is_empty() {
        return Err("empty fscrypt key".into());
    }
    // Same key expansion as canonical init-c; no new credential format.
    let padded: Vec<u8> = (0..64).map(|i| key[i % key.len()]).collect();
    let identifier = add(&padded)?;
    if identifier != policy {
        return Err("recovery key does not match fscrypt policy".into());
    }
    unlocked(&identifier)
}

fn test_fixture_password() -> Result<String> {
    // This file exists only in explicitly built test initrds. Neither the
    // password nor a random host key is carried in the kernel command line.
    let password = fs::read_to_string("/etc/initos-test-password")?;
    if password.trim().is_empty() {
        return Err("empty test fixture password".into());
    }
    Ok(password.trim().to_owned())
}

/// Fresh provisioning: a nonempty password, confirmed, with bounded retries.
/// EOF or a closed console returns an error — never a default password and
/// never an unauthenticated fallback on a secure root.
fn confirmed_password(read: &mut dyn FnMut(&str) -> Result<String>) -> Result<String> {
    for attempt in 1..=3 {
        let password = read("Enter host unlock password: ")?;
        if password.is_empty() {
            eprintln!("initos: password must be nonempty (attempt {attempt}/3)");
            continue;
        }
        let confirm = read("Confirm host unlock password: ")?;
        if confirm != password {
            eprintln!("initos: passwords do not match (attempt {attempt}/3)");
            continue;
        }
        return Ok(password);
    }
    Err(
        "no nonempty confirmed password after 3 attempts; reboot to retry signed provisioning"
            .into(),
    )
}

fn provisioning_password() -> Result<String> {
    if std::env::var("INITOS_TEST_MODE").as_deref() == Ok("1")
        && std::env::var("INITOS_TEST_PROVISION").as_deref() == Ok("1")
    {
        return test_fixture_password();
    }
    confirmed_password(&mut |prompt| crate::cmd::read_secret(prompt))
}

/// Resume of an interrupted or completed provision: one password entry is
/// enough because existing ciphertext either decrypts or fails loudly.
fn provisioning_resume_password() -> Result<String> {
    if std::env::var("INITOS_TEST_MODE").as_deref() == Ok("1")
        && std::env::var("INITOS_TEST_PROVISION").as_deref() == Ok("1")
    {
        return test_fixture_password();
    }
    let password = crate::cmd::read_secret("Enter host unlock password: ")?;
    if password.is_empty() {
        return Err("password must not be empty".into());
    }
    Ok(password)
}

// Never replace an existing recovery key, including after interruption. link()
// publishes atomically without rename()'s overwrite behavior.
pub(crate) fn save_recovery(path: &Path, password: &str, key: &[u8]) -> Result<()> {
    if password.is_empty() {
        return Err("password must not be empty".into());
    }
    let parent = path.parent().ok_or("recovery file has no parent")?;
    let temporary = parent.join(".c.age.pending");
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        let encryptor = age::Encryptor::with_user_passphrase(password.to_owned().into());
        let mut writer = encryptor.wrap_output(file)?;
        writer.write_all(key)?;
        writer.finish()?.sync_all()?;
        fs::hard_link(&temporary, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    // Stale encrypted temporary files never authorize regeneration or policy
    // changes. A crash before publication requires operator inspection.
    let _ = fs::remove_file(&temporary);
    result
}

/// Publish a `.c.age.pending` temporary that decrypts with the entered
/// password: the hard link is the same atomic publication save_recovery uses.
fn publish_pending(pending: &Path, recovery: &Path) -> Result<()> {
    fs::hard_link(pending, recovery)?;
    File::open(recovery.parent().ok_or("recovery file has no parent")?)?.sync_all()?;
    let _ = fs::remove_file(pending);
    Ok(())
}

/// Key decision when the canonical recovery file is missing but a
/// `.c.age.pending` temporary exists from an interrupted write. An existing
/// fscrypt policy means the pending key may be the only recoverable key:
/// never regenerate, fail with inspection guidance instead. Without a policy
/// nothing is encrypted yet, so a decryptable temporary is published as-is
/// and an undecryptable one is safely replaced by the same canonical fresh
/// provision.
fn interrupted_key(
    pending: &Path,
    recovery: &Path,
    password: &str,
    has_policy: bool,
    generate: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    if has_policy {
        return Err(
            "existing encrypted STATE without published recovery key; the key may only be inside /z/initos/.c.age.pending or the TPM; refusing to regenerate - inspect the pending file before any reprovisioning".into(),
        );
    }
    match recover(pending, password) {
        Ok(key) => {
            publish_pending(pending, recovery)?;
            Ok(key)
        }
        Err(_) => {
            fs::remove_file(pending)?;
            let key = generate()?;
            save_recovery(recovery, password, &key)?;
            Ok(key)
        }
    }
}

/// Fresh random host key: 32 bytes of urandom as hex, with the STATE
/// initos directory created before any ciphertext is written.
fn new_random_key(state: &Path) -> Result<Vec<u8>> {
    let mut random = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    fs::create_dir_all(state.join("initos"))?;
    File::open(state)?.sync_all()?;
    // ASCII encoding preserves compatibility with the existing TPM/CLI
    // recovery APIs; 32 random bytes supply 256 bits of entropy.
    Ok(crate::fscrypt::hex(&random).into_bytes())
}

fn seal(key: &[u8], secure: bool) -> Result<()> {
    use crate::tpm2 as t;
    let mut dev = t::open()?;
    let handle = if secure {
        t::DEFAULT_SEALED_HANDLE_SECURE
    } else {
        t::DEFAULT_SEALED_HANDLE_DEV
    };
    if t::object_exists(&mut dev, handle)? {
        if crate::boot::unseal_key(secure)? != key {
            return Err(
                "existing TPM object does not match recovery key; explicit reseal required".into(),
            );
        }
        return Ok(());
    }
    if !t::object_exists(&mut dev, t::DEFAULT_PRIMARY_HANDLE)? {
        let primary = t::create_primary(&mut dev)?;
        t::evict_control(&mut dev, primary, t::DEFAULT_PRIMARY_HANDLE)?;
        t::flush_context(&mut dev, primary)?;
    }
    let session = t::start_policy_session(&mut dev)?;
    t::policy_pcr(&mut dev, session)?;
    let digest = t::policy_get_digest(&mut dev, session)?;
    t::flush_context(&mut dev, session)?;
    let mut secret = if secure {
        b"secc:".to_vec()
    } else {
        b"devc:".to_vec()
    };
    secret.extend_from_slice(key);
    let (private, public) = t::create(&mut dev, t::DEFAULT_PRIMARY_HANDLE, &secret, &digest)?;
    let loaded = t::load(&mut dev, t::DEFAULT_PRIMARY_HANDLE, &private, &public)?;
    // No eviction: an occupied handle is never silently replaced.
    t::evict_control(&mut dev, loaded, handle)?;
    t::flush_context(&mut dev, loaded)?;
    Ok(())
}

/// Complete an interrupted seal after recovery, without replacing any handle.
pub(crate) fn seal_after_recovery(key: &[u8], secure: bool) -> Result<()> {
    use crate::tpm2 as t;
    if !Path::new("/dev/tpmrm0").exists() {
        return Ok(());
    }
    let handle = if secure {
        t::DEFAULT_SEALED_HANDLE_SECURE
    } else {
        t::DEFAULT_SEALED_HANDLE_DEV
    };
    let mut dev = t::open()?;
    if !t::object_exists(&mut dev, handle)? {
        seal(key, secure)?;
    }
    // Occupied objects may have a different PCR policy. Recovery authorizes
    // unlock, not replacing an existing TPM object.
    Ok(())
}

/// Provisioning TPM step, after STATE is unlocked and the recovery key
/// provably matches the on-disk policy (unlock_existing). An existing sealed
/// object is left untouched: PID 1 may already have extended PCR 7 this
/// boot, so unsealing here would fail on the changed policy, and a stale
/// object is never silently replaced. Only a missing object is created.
/// TPM health is never claimed for an untested object.
pub(crate) fn provision_tpm_step(
    key: &[u8],
    tpm_present: bool,
    object_exists: bool,
    create: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<()> {
    if !tpm_present {
        eprintln!("initos: no TPM; STATE requires recovery password at boot");
        return Ok(());
    }
    if object_exists {
        eprintln!(
            "initos: TPM sealed object already exists; leaving it unchanged (no unseal attempted; TPM protection not re-verified)"
        );
        return Ok(());
    }
    create(key)
}

fn provision_tpm(key: &[u8], secure: bool) -> Result<()> {
    use crate::tpm2 as t;
    let (tpm_present, object_exists) = if Path::new("/dev/tpmrm0").exists() {
        let handle = if secure {
            t::DEFAULT_SEALED_HANDLE_SECURE
        } else {
            t::DEFAULT_SEALED_HANDLE_DEV
        };
        let mut dev = t::open()?;
        (true, t::object_exists(&mut dev, handle)?)
    } else {
        (false, false)
    };
    provision_tpm_step(key, tpm_present, object_exists, |key| seal(key, secure))
}

/// Provision or resume STATE. Existing ciphertext always wins over randomness.
pub fn init_c(state: &Path, secure: bool) -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("STATE provisioning requires root".into());
    }
    let c = state.join("c");
    let recovery = state.join("initos/c.age");
    let pending = state.join("initos/.c.age.pending");
    // Serialize the entire operation, including password entry.
    let lock = File::open(state)?;
    use std::os::fd::AsRawFd;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("STATE provisioning is already running".into());
    }
    let policy = if c.exists() {
        let policy = crate::fscrypt::policy_identifier(c.to_str().ok_or("invalid STATE path")?)?;
        if !recovery.exists() && (policy.is_some() || fs::read_dir(&c)?.next().is_some()) {
            let pending_hint = if pending.exists() {
                "; /z/initos/.c.age.pending exists and may hold the only recoverable key"
            } else {
                ""
            };
            return Err(format!(
                "existing c without recovery key; refusing to reprovision{pending_hint}"
            )
            .into());
        }
        policy
    } else {
        None
    };
    let password = if recovery.exists() || pending.exists() {
        provisioning_resume_password()?
    } else {
        provisioning_password()?
    };
    let key = if recovery.exists() {
        // Published ciphertext always wins, including after an interruption.
        recover(&recovery, &password)?
    } else if pending.exists() {
        interrupted_key(&pending, &recovery, &password, policy.is_some(), || {
            new_random_key(state)
        })?
    } else {
        retained_or_new(&recovery, &password, || new_random_key(state))?
    };
    fs::create_dir_all(&c)?;
    unlock_existing(&c, &key)?;
    provision_tpm(&key, secure)?;
    eprintln!("initos: STATE provisioning complete");
    Ok(())
}

/// Add the retained key and complete only canonical encrypted directories.
pub(crate) fn unlock_existing(c: &Path, key: &[u8]) -> Result<()> {
    if key.is_empty() {
        return Err("empty fscrypt key".into());
    }
    let mut padded = vec![0; 64];
    for (i, byte) in padded.iter_mut().enumerate() {
        *byte = key[i % key.len()];
    }
    let dir = c.to_str().ok_or("invalid STATE path")?;
    let identifier = crate::fscrypt::add_key(dir, &padded)?;
    let existing_policy = crate::fscrypt::policy_identifier(dir)?;
    match existing_policy {
        Some(existing) if existing != identifier => {
            return Err("recovery key does not match fscrypt policy".into());
        }
        Some(_) => {}
        None => crate::fscrypt::set_policy(dir, &identifier)?,
    }
    for relative in ["home/root", "home/system/etc", "mnt"] {
        fs::create_dir_all(c.join(relative))?;
    }
    File::open(&c)?.sync_all()?;
    Ok(())
}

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
                let name =
                    it.next().ok_or("console-login: --user requires a user name")?;
                if name.starts_with("--") {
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
}

/// Resolve a user by literal name or numeric UID through passwd. Called
/// only AFTER age authentication succeeded (no pre-auth account probing).
/// An all-digits value selects the account BY UID (u32; overflow or an
/// unknown uid is a hard error and never falls back to a name lookup);
/// anything else is a literal name. A missing account is a hard error:
/// the supervisor retries, and there is never a root fallback in user mode.
fn resolve_user(value: &str) -> Result<UserRecord> {
    use std::ffi::CString;
    if value.bytes().all(|b| b.is_ascii_digit()) {
        let uid: u32 = value
            .parse()
            .map_err(|_| format!("console-login: --user {value}: not a valid UID"))?;
        let pwd = unsafe { libc::getpwuid(uid) };
        passwd_record(pwd, &format!("uid {uid}"))
    } else {
        let c_name = CString::new(value)?;
        let pwd = unsafe { libc::getpwnam(c_name.as_ptr()) };
        passwd_record(pwd, &format!("user {value}"))
    }
}

/// Build the UserRecord from a passwd entry, or fail without a root
/// fallback when the account does not exist.
fn passwd_record(pwd: *const libc::passwd, key: &str) -> Result<UserRecord> {
    use std::ffi::CStr;
    if pwd.is_null() {
        return Err(format!(
            "console-login: {key} not found: the target account must exist (no root fallback)"
        )
        .into());
    }
    unsafe {
        Ok(UserRecord {
            name: CStr::from_ptr((*pwd).pw_name).to_string_lossy().into_owned(),
            uid: (*pwd).pw_uid,
            gid: (*pwd).pw_gid,
            home: CStr::from_ptr((*pwd).pw_dir).to_string_lossy().into_owned(),
        })
    }
}

/// Identity switching, split from the libc calls so the drop ORDER is
/// unit-testable with a fake backend: ambient caps cleared, then
/// supplementary groups (root still required), then gid, then uid — the
/// last call is irreversible and must never run before the others succeed.
trait IdentitySwitch {
    fn clear_ambient_caps(&mut self) -> Result<()>;
    fn initgroups(&mut self, name: &str, gid: u32) -> Result<()>;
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
            libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0)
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

    fn initgroups(&mut self, name: &str, gid: u32) -> Result<()> {
        use std::ffi::CString;
        let c_name = CString::new(name)?;
        if unsafe { libc::initgroups(c_name.as_ptr(), gid) } != 0 {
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
    identity.initgroups(&record.name, record.gid)?;
    identity.setgid(record.gid)?;
    // Last and permanent.
    identity.setuid(record.uid)
}

/// Interactive shell environment for the dropped user: HOME/USER/LOGNAME
/// from the passwd record, busybox first in PATH, and the inherited (Nix
/// profile) bins preserved only when PATH was already set.
fn user_shell_env(record: &UserRecord, inherited_path: Option<&str>) -> Vec<(String, String)> {
    let path = match inherited_path {
        Some(p) if !p.is_empty() => format!("/opt/busybox/bin:{p}"),
        _ => "/opt/busybox/bin".to_string(),
    };
    vec![
        ("HOME".to_string(), record.home.clone()),
        ("USER".to_string(), record.name.clone()),
        ("LOGNAME".to_string(), record.name.clone()),
        ("SHELL".to_string(), "/opt/busybox/bin/sh".to_string()),
        ("PATH".to_string(), path),
        ("PWD".to_string(), record.home.clone()),
        ("TERM".to_string(), "linux".to_string()),
    ]
}

/// Only physical console children use this environment; SSH retains its
/// negotiated terminal. Root recovery deliberately keeps its existing cwd.
fn console_shell_command() -> std::process::Command {
    let mut command = std::process::Command::new("/opt/busybox/bin/sh");
    command
        .arg("-i")
        .env_remove("KEY")
        .env_remove("FSCRYPT_KEY")
        .env("TERM", "linux");
    command
}

fn configure_user_shell(
    command: &mut std::process::Command,
    record: &UserRecord,
    inherited_path: Option<&str>,
) -> Result<()> {
    if !Path::new(&record.home).is_absolute() {
        return Err("console-login: passwd home must be absolute (no root fallback)".into());
    }
    // BusyBox ash needs -l as well as -i to read /etc/profile and ~/.profile.
    // This only configures the normal-user command after apply_identity;
    // profile code therefore never executes with the authenticator's root
    // credentials. Keep the root recovery shell non-login.
    command.arg("-l");
    command.current_dir(&record.home);
    command.envs(user_shell_env(record, inherited_path));
    Ok(())
}

/// Authenticate by age decryption AND the candidate's kernel-derived fscrypt
/// identifier matching actual provisioned STATE, never by unlocked status alone.
/// No shell is constructed before authentication succeeds.
///
/// Without arguments: canonical root recovery console (PID1 locked-state
/// rescue; unchanged cwd, TERM=linux). With `--user NAME|UID`:
/// after root-side authentication the identity is dropped to the existing
/// account (all-digits value selects by UID) — supplementary groups, gid,
/// then all-three-ids uid — before the busybox login shell execs with that
/// user's HOME/PWD/USER/LOGNAME and actual home cwd. The password never enters env, argv or logs;
/// the child retains no root capabilities or saved uid.
pub fn console_login() -> Result<()> {
    console_login_args(&[])
}

pub fn console_login_args(args: &[String]) -> Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let parsed = parse_console_login_args(args)?;
    // mesh-init may pipe child stdio to its journal. Open the actual console
    // here instead; authentication must not read a log pipe or inherit EOF.
    let console = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/console")?;
    for fd in 0..=2 {
        if unsafe { libc::dup2(console.as_raw_fd(), fd) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    rescue_console_available(Path::new("/z/initos/c.age"))?;
    loop {
        let password = crate::cmd::read_secret("Unlock password: ")?;
        if password.is_empty() {
            return Err("console closed or empty password".into());
        }
        // exec(2) never returns on success, so Ok(Ok(())) is unreachable:
        // Ok(Err(..)) is a post-authentication failure (identity drop or
        // exec), the outer Err is the pre-authentication age failure.
        let outcome = authenticated(Path::new("/z/initos/c.age"), &password, || {
            type ClosureResult = std::result::Result<(), Box<dyn std::error::Error>>;
            let spawn = |message: &str| -> ClosureResult {
                eprintln!("{message}");
                let mut command = console_shell_command();
                // exec(2) only returns on failure: success replaces the image.
                let error = command.exec();
                Err(error.into())
            };
            match &parsed.user {
                None => spawn("Authenticated rescue console"),
                Some(name) => {
                    let record = resolve_user(name)?;
                    let mut identity = OsIdentity;
                    apply_identity(&mut identity, &record)?;
                    let mut command = console_shell_command();
                    // exec applies cwd after the identity drop above, so home
                    // permissions are checked as the user, never as root.
                    configure_user_shell(
                        &mut command,
                        &record,
                        std::env::var("PATH").ok().as_deref(),
                    )?;
                    // exec(2) only returns on failure: success replaces the image.
                    let error = command.exec();
                    Err(error.into())
                }
            }
        });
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

    #[derive(Default)]
    struct FakeIdentity {
        log: Vec<&'static str>,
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
        fn initgroups(&mut self, _name: &str, _gid: u32) -> Result<()> {
            self.step("initgroups")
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
            gid: 100,
            home: "/home/system".to_string(),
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
            ConsoleLoginArgs { user: Some(system.clone()) }
        );
        // `--user` without a value, an option-looking value, and unknown
        // arguments are errors — the supervisor restarts, no default user.
        assert!(parse_console_login_args(&["--user".to_string()]).is_err());
        assert!(parse_console_login_args(&["--user".to_string(), "--root".to_string()]).is_err());
        assert!(parse_console_login_args(&["nowhere".to_string()]).is_err());
    }

    #[test]
    fn console_login_parses_numeric_uid_as_user_value() {
        // All digits pass through verbatim: UID resolution happens after
        // authentication, the parse never interprets the value.
        assert_eq!(
            parse_console_login_args(&["--user".to_string(), "1000".to_string()]).unwrap(),
            ConsoleLoginArgs { user: Some("1000".to_string()) }
        );
    }

    #[test]
    fn console_login_numeric_uid_resolves_by_uid_never_name() {
        // An overflowing all-digits value is a hard error: no name-lookup
        // fallback, no partial numeric interpretation.
        assert!(resolve_user("99999999999999999999").is_err());
        // A known numeric UID resolves through passwd (read-only lookup,
        // no setuid anywhere in this path).
        let root = resolve_user("0").unwrap();
        assert_eq!(root.uid, 0);
        assert_eq!(root.name, "root");
    }

    #[test]
    fn identity_drop_is_ordered_and_irreversible_step_is_last() {
        let record = user_record();
        let mut identity = FakeIdentity::default();
        apply_identity(&mut identity, &record).unwrap();
        assert_eq!(
            identity.log,
            vec!["clear_ambient_caps", "initgroups", "setgid", "setuid"],
            "supplementary groups need root; uid drop must come last"
        );

        // A failing earlier step must never reach the permanent uid drop.
        let mut identity = FakeIdentity { fail_at: Some("initgroups"), ..Default::default() };
        assert!(apply_identity(&mut identity, &record).is_err());
        assert_eq!(identity.log, vec!["clear_ambient_caps"]);
        assert!(!identity.log.contains(&"setuid"));

        let mut identity = FakeIdentity { fail_at: Some("setgid"), ..Default::default() };
        assert!(apply_identity(&mut identity, &record).is_err());
        assert!(!identity.log.contains(&"setuid"));
    }

    #[test]
    fn user_shell_environment_is_predictable() {
        let record = user_record();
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
        assert_eq!(get("SHELL"), "/opt/busybox/bin/sh");
        assert_eq!(
            get("PATH"),
            "/opt/busybox/bin:/run/current-system/sw/bin",
            "busybox first, inherited bins only when PATH was set"
        );
        assert_eq!(user_shell_env(&record, None)[4].1, "/opt/busybox/bin");
        assert_eq!(user_shell_env(&record, Some(""))[4].1, "/opt/busybox/bin");
    }

    #[test]
    fn physical_console_shell_sets_term_without_changing_root_cwd() {
        let command = console_shell_command();
        assert_eq!(command.get_current_dir(), None);
        assert_eq!(command.get_args().collect::<Vec<_>>(), vec!["-i"]);
        assert!(command.get_envs().any(|(key, value)| {
            key == "TERM" && value == Some(std::ffi::OsStr::new("linux"))
        }));
    }

    #[test]
    fn user_shell_uses_passwd_home_for_actual_cwd_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = user_record();
        record.name = "another-user".to_string();
        record.home = dir.path().to_str().unwrap().to_string();
        // Run only the shell setup, not real credential changes in the test
        // runner. Identity-drop order is covered separately above.
        let mut command = std::process::Command::new("/bin/sh");
        configure_user_shell(&mut command, &record, None).unwrap();
        assert_eq!(command.get_current_dir(), Some(dir.path()));
        assert_eq!(command.get_args().collect::<Vec<_>>(), vec!["-l"]);
        // Avoid reading the test runner's /etc/profile in this environment-only
        // check. Real login/profile behavior is tested in an isolated root below.
        let mut command = std::process::Command::new("/bin/sh");
        command.current_dir(&record.home).envs(user_shell_env(&record, None));
        let output = command
            .args(["-c", "printf '%s\\n' \"$TERM\" \"$HOME\" \"$PWD\" \"$USER\"; /bin/pwd -P"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let home = dir.path().canonicalize().unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("linux\n{0}\n{0}\nanother-user\n{0}\n", home.display())
        );

        record.home = dir.path().join("missing").to_str().unwrap().to_string();
        let mut command = std::process::Command::new("/bin/sh");
        configure_user_shell(&mut command, &record, None).unwrap();
        assert!(command.arg("-c").arg("exit 0").status().is_err());
        record.home = "relative-home".to_string();
        assert!(configure_user_shell(&mut command, &record, None).is_err());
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
        ).unwrap();
        fs::write(
            root.path().join("home/system/.profile"),
            "printf 'user-profile system=%s\\n' \"$SYSTEM_PROFILE\"\n",
        ).unwrap();

        let record = user_record();
        for normal_user in [true, false] {
            let mut shell = console_shell_command();
            if normal_user {
                configure_user_shell(&mut shell, &record, None).unwrap();
            }
            // Execute the real command's argv/environment in an isolated fixture
            // root, with kernel-enforced non-root credentials before shell exec.
            // The production identity-drop order is covered by FakeIdentity.
            let mut sandbox = std::process::Command::new(&bwrap);
            sandbox.args(["--unshare-user", "--uid", "1000", "--gid", "100", "--ro-bind"]);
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
            let output = sandbox.args([
                "-c",
                "printf 'body home=%s cwd=%s term=%s\\n' \"$HOME\" \"$PWD\" \"$TERM\"",
            ]).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let stdout = String::from_utf8(output.stdout).unwrap();
            if normal_user {
                // Some BusyBox builds print an interactive welcome banner.
                assert!(stdout.ends_with(
                    "system-profile uid=1000 gid=100 cwd=/home/system term=linux\n\
                     user-profile system=loaded\n\
                     body home=/home/system cwd=/home/system term=linux\n"
                ), "{stdout}");
            } else {
                assert!(!stdout.contains("system-profile"), "{stdout}");
                assert!(!stdout.contains("user-profile"), "{stdout}");
                assert!(stdout.ends_with("body home= cwd=/ term=linux\n"), "{stdout}");
            }
        }
    }

    #[test]
    fn recovery_survives_resume_and_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.age");
        save_recovery(&path, "chosen password", b"original key").unwrap();
        let ciphertext = fs::read(&path).unwrap();
        assert_eq!(recover(&path, "chosen password").unwrap(), b"original key");
        assert!(recover(&path, "wrong password").is_err());
        assert!(recover(&path, "").is_err());
        assert!(save_recovery(&path, "new password", b"replacement").is_err());
        assert_eq!(fs::read(&path).unwrap(), ciphertext);
        assert_eq!(recover(&path, "chosen password").unwrap(), b"original key");
    }

    #[test]
    fn interruption_retains_key_and_authentication_controls_action() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.age");
        let generated = Cell::new(0);
        let generate = || {
            generated.set(generated.get() + 1);
            Ok(b"retained random key".to_vec())
        };
        let key = retained_or_new(&path, "password", generate).unwrap();
        // Simulated interruption immediately after recovery publication,
        // before a policy, directories, or a TPM object existed.
        assert_eq!(retained_or_new(&path, "password", generate).unwrap(), key);
        assert_eq!(generated.get(), 1);
        assert!(retained_or_new(&path, "wrong", generate).is_err());
        let shells = Cell::new(0);
        assert!(authenticated_with(&path, "", |_| Ok(()), || shells.set(1)).is_err());
        assert_eq!(shells.get(), 0);
        assert!(authenticated_with(&path, "wrong", |_| Ok(()), || shells.set(1)).is_err());
        assert_eq!(shells.get(), 0);
        authenticated_with(&path, "password", |_| Ok(()), || shells.set(1)).unwrap();
        assert_eq!(shells.get(), 1);
        fs::write(&path, b"interrupted/corrupt ciphertext").unwrap();
        assert!(retained_or_new(&path, "password", generate).is_err());
        assert_eq!(generated.get(), 1);
    }

    #[test]
    fn replaced_envelope_is_not_state_authentication_even_when_already_unlocked() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake.age");
        save_recovery(&path, "attacker password", b"wrong key").unwrap();
        let shell = Cell::new(false);
        for already_unlocked in [false, true] {
            let checked = Cell::new(false);
            let result = authenticated_with(&path, "attacker password", |key| {
                assert_eq!(key, b"wrong key");
                validate_state_key(key, Some(vec![1; 16]), |_| {
                    // The kernel accepts an unrelated candidate too.
                    Ok(vec![2; 16])
                }, |_| {
                    checked.set(true);
                    assert!(already_unlocked);
                    Ok(())
                })
            }, || shell.set(true));
            assert!(result.is_err());
            assert!(!checked.get(), "cached unlock must not authorize a wrong candidate");
            assert!(!shell.get());
        }
    }

    #[test]
    fn state_authentication_requires_policy_match_and_usable_key() {
        use std::cell::Cell;
        for policy in [None, Some(vec![]), Some(vec![1; 15])] {
            assert!(validate_state_key(b"key", policy,
                |_| panic!("missing/invalid policy must fail before adding a key"),
                |_| panic!("must not reach unlock")).is_err());
        }
        for already_unlocked in [false, true] {
            let usable = Cell::new(false);
            validate_state_key(b"key", Some(vec![1; 16]), |expanded| {
                assert_eq!(expanded.len(), 64);
                assert_eq!(&expanded[..6], b"keykey");
                Ok(vec![1; 16])
            }, |_| {
                // Both newly-unlocked and already-unlocked paths must check.
                let _ = already_unlocked;
                usable.set(true);
                Ok(())
            }).unwrap();
            assert!(usable.get());
        }
        assert!(validate_state_key(b"key", Some(vec![1; 16]),
            |_| Ok(vec![1; 16]), |_| Err("kernel key unavailable".into())).is_err());
        assert!(validate_state_key(b"", Some(vec![1; 16]),
            |_| panic!("empty key"), |_| Ok(())).is_err());
        // Unencrypted, absent, or unsupported filesystems are not credentials.
        let dir = tempfile::tempdir().unwrap();
        assert!(authenticate_state_key(dir.path(), b"key").is_err());
        assert!(authenticate_state_key(&dir.path().join("missing"), b"key").is_err());
    }

    #[test]
    fn fresh_provision_requires_nonempty_confirmed_password_with_retries() {
        // Empty first entry retries; a good password then confirmed wins.
        let inputs = &mut ["", "first", "first", "unused"].iter();
        let mut read = |prompt: &str| -> Result<String> {
            assert!(
                prompt.starts_with("Enter host unlock password")
                    || prompt.starts_with("Confirm host unlock password")
            );
            Ok(inputs.next().unwrap().to_string())
        };
        assert_eq!(confirmed_password(&mut read).unwrap(), "first");

        // Mismatch retries, then a matching pair wins.
        let inputs = &mut ["aaa", "bbb", "ccc", "ccc"].iter();
        let mut read = |_prompt: &str| -> Result<String> { Ok(inputs.next().unwrap().to_string()) };
        assert_eq!(confirmed_password(&mut read).unwrap(), "ccc");

        // Three failed attempts (including EOF, which reads as empty) are a
        // hard error: no default password, no unauthenticated fallback.
        let inputs = &mut ["", "", "", "", "", ""].iter();
        let mut read =
            |_prompt: &str| -> Result<String> { Ok(inputs.next().unwrap_or(&"").to_string()) };
        assert!(confirmed_password(&mut read).is_err());
    }

    #[test]
    fn interrupted_pending_is_published_replaced_or_refused() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join(".c.age.pending");
        let recovery = dir.path().join("c.age");
        let generated = Cell::new(0);
        let generate = || {
            generated.set(generated.get() + 1);
            Ok(b"replacement key".to_vec())
        };
        // A complete, decryptable temporary publishes without regeneration.
        // Simulate the interruption point: encrypted temp file written and
        // synced, crash before the atomic link.
        let first_recovery = dir.path().join("c.age");
        save_recovery(&first_recovery, "chosen password", b"interrupted key").unwrap();
        fs::rename(&first_recovery, &pending).unwrap();
        let key = interrupted_key(&pending, &recovery, "chosen password", false, generate).unwrap();
        assert_eq!(key, b"interrupted key");
        assert_eq!(generated.get(), 0);
        assert!(recovery.is_file());
        assert!(!pending.exists());
        assert_eq!(
            recover(&recovery, "chosen password").unwrap(),
            b"interrupted key"
        );

        // Garbage temporary with no policy: safely replaced by a fresh
        // canonical provision; the stale file is gone afterwards.
        let pending = dir.path().join(".c.age.pending2");
        fs::write(&pending, b"garbage from an interrupted write").unwrap();
        let recovery2 = dir.path().join("c.age2");
        let key = interrupted_key(&pending, &recovery2, "any password", false, generate).unwrap();
        assert_eq!(key, b"replacement key");
        assert_eq!(generated.get(), 1);
        assert!(!pending.exists());
        assert!(recover(&recovery2, "any password").unwrap() == b"replacement key");

        // An existing policy without published ciphertext: never regenerate.
        let pending = dir.path().join(".c.age.pending3");
        fs::write(&pending, b"maybe the only recoverable key").unwrap();
        let recovery3 = dir.path().join("c.age3");
        assert!(interrupted_key(&pending, &recovery3, "chosen password", true, generate).is_err());
        assert_eq!(generated.get(), 1);
        assert!(pending.is_file());
        assert!(!recovery3.exists());
    }

    #[test]
    fn rescue_console_requires_a_published_recovery_key() {
        let dir = tempfile::tempdir().unwrap();
        let c_age = dir.path().join("c.age");
        assert!(rescue_console_available(&c_age).is_err());
        fs::write(&c_age, b"ciphertext").unwrap();
        rescue_console_available(&c_age).unwrap();
    }

    #[test]
    fn provisioning_tpm_step_is_idempotent_and_never_replaces_objects() {
        use std::cell::Cell;
        let created = Cell::new(0);
        let create = |_: &[u8]| {
            created.set(created.get() + 1);
            Ok(())
        };
        // Already provisioned and unlocked: never unseal, never re-create.
        provision_tpm_step(b"key", true, true, create).unwrap();
        assert_eq!(created.get(), 0);
        // No TPM: nothing created, no error.
        provision_tpm_step(b"key", false, false, create).unwrap();
        assert_eq!(created.get(), 0);
        // Missing object on a present TPM: exactly one creation.
        provision_tpm_step(b"key", true, false, create).unwrap();
        assert_eq!(created.get(), 1);
        // Creation failure propagates (first provision is a different case
        // from post-unlock reseal: no durable recovery protection yet).
        let create = |_: &[u8]| -> Result<()> { Err("mock seal err".into()) };
        assert!(provision_tpm_step(b"key", true, false, create).is_err());
    }
}

//! Canonical STATE provisioning, boot-time unlock, and TPM sealing.
//! Recovery ciphertext is durable before any encryption policy is installed.
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

// Mirror boot diagnostics into boot_log (no-op outside PID 1 boot), never secrets.
macro_rules! eprintln {
    ($($arg:tt)*) => {
        $crate::boot_eprintln!($($arg)*)
    };
}

const DEV_TPM_PREFIX: &[u8] = b"devc:";
const SECURE_TPM_PREFIX: &[u8] = b"secc:";

// age 0.11's target_scrypt_work_factor() extrapolates linearly from
// L2-cached log_n=10 with no memory cap, choosing log_n>=20 (>=1 GiB)
// on fast release CPUs and OOMing constrained initrd/VM environments.
// Pin release builds to log_n=18 (N=2^18, r=8, p=1 => 256 MiB, matching
// upstream age CLI default) and debug builds to log_n=14 (~1s unoptimized)
// so unit tests and debug QEMU runs stay fast.
#[cfg(not(debug_assertions))]
pub(crate) const SCRYPT_WORK_FACTOR: u8 = 18;
#[cfg(debug_assertions)]
pub(crate) const SCRYPT_WORK_FACTOR: u8 = 14;

// Match upstream age CLI's maxWorkFactor (22) so release-encrypted files
// (log_n=18) remain decryptable on slower CPUs / debug builds, while
// preserving backwards compatibility with existing host c.age files.
pub(crate) const SCRYPT_MAX_WORK_FACTOR: u8 = 22;

pub(crate) fn scrypt_recipient(passphrase: String) -> age::scrypt::Recipient {
    let mut recipient = age::scrypt::Recipient::new(passphrase.into());
    recipient.set_work_factor(SCRYPT_WORK_FACTOR);
    recipient
}

pub(crate) fn scrypt_identity(passphrase: String) -> age::scrypt::Identity {
    let mut identity = age::scrypt::Identity::new(passphrase.into());
    identity.set_max_work_factor(SCRYPT_MAX_WORK_FACTOR);
    identity
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn recover(path: &Path, password: &str) -> Result<Vec<u8>> {
    if password.trim().is_empty() {
        return Err("password must not be empty".into());
    }
    let key = decrypt_age_with_key_file(path, password.as_bytes())?;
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

pub(crate) fn authenticated<T>(
    path: &Path,
    password: &str,
    action: impl FnOnce() -> T,
) -> Result<T> {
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
    if password.trim().is_empty() {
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
        let recipient = scrypt_recipient(password.to_owned());
        let encryptor = age::Encryptor::with_recipients(std::iter::once(
            &recipient as &dyn age::Recipient,
        ))?;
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
    confirm_replacement_password: impl FnOnce() -> Result<String>,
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
            let confirmed = confirm_replacement_password()?;
            fs::remove_file(pending)?;
            let key = generate()?;
            save_recovery(recovery, &confirmed, &key)?;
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

/// Seal `secret` with `prefix` to `persistent_handle` under `primary` using a
/// PCR SHA256:7 policy. When `overwrite` is true, any existing object at
/// `persistent_handle` is evicted first; otherwise an occupied handle fails.
pub fn seal_to_handle(
    dev: &mut (impl Read + Write),
    primary: u32,
    secret: &[u8],
    prefix: &[u8],
    persistent_handle: u32,
    overwrite: bool,
) -> Result<()> {
    use crate::tpm2 as t;

    let policy = t::start_policy_session(dev)?;
    let digest_res = (|| -> Result<Vec<u8>> {
        t::policy_pcr(dev, policy)?;
        t::policy_get_digest(dev, policy)
    })();
    let flush_policy = t::flush_context(dev, policy);
    let digest = digest_res?;
    flush_policy?;
    eprintln!(
        "initos: policy digest ({} bytes): {}",
        digest.len(),
        t::hex(&digest)
    );

    let mut payload = Vec::with_capacity(prefix.len() + secret.len());
    payload.extend_from_slice(prefix);
    payload.extend_from_slice(secret);

    let (private, public) = t::create(dev, primary, &payload, &digest)?;
    eprintln!(
        "initos: created sealed object (priv={}, pub={})",
        private.len(),
        public.len()
    );

    let loaded = t::load(dev, primary, &private, &public)?;
    eprintln!("initos: loaded transient=0x{:08X}", loaded);

    if overwrite {
        t::try_evict_persistent(dev, persistent_handle);
    }
    let evict_res = t::evict_control(dev, loaded, persistent_handle);
    let flush_loaded = t::flush_context(dev, loaded);
    evict_res?;
    flush_loaded?;
    Ok(())
}

fn seal(key: &[u8], secure: bool) -> Result<()> {
    use crate::tpm2 as t;
    let mut dev = t::open()?;
    let (handle, prefix) = if secure {
        (t::DEFAULT_SEALED_HANDLE_SECURE, SECURE_TPM_PREFIX)
    } else {
        (t::DEFAULT_SEALED_HANDLE_DEV, DEV_TPM_PREFIX)
    };
    if t::object_exists(&mut dev, handle)? {
        if unseal_key(secure)? != key {
            return Err(
                "existing TPM object does not match recovery key; explicit reseal required".into(),
            );
        }
        return Ok(());
    }
    if !t::object_exists(&mut dev, t::DEFAULT_PRIMARY_HANDLE)? {
        let primary = t::create_primary(&mut dev)?;
        let evict_res = t::evict_control(&mut dev, primary, t::DEFAULT_PRIMARY_HANDLE);
        let flush_res = t::flush_context(&mut dev, primary);
        evict_res?;
        flush_res?;
    }
    // No eviction: an occupied handle is never silently replaced.
    seal_to_handle(&mut dev, t::DEFAULT_PRIMARY_HANDLE, key, prefix, handle, false)
}

/// Unseal the key from TPM and return raw bytes.
pub fn unseal_key(secure_boot: bool) -> Result<Vec<u8>> {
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

pub fn unseal_key_from_handle(handle: u32, prefix: &[u8], mode: &str) -> Result<Vec<u8>> {
    eprintln!("initos: unseal handle=0x{:08X}", handle);
    let mut dev = crate::tpm2::open()?;
    let session = crate::tpm2::start_policy_session(&mut dev)?;
    let unsealed = (|| -> Result<Vec<u8>> {
        crate::tpm2::policy_pcr(&mut dev, session)?;
        let digest = crate::tpm2::policy_get_digest(&mut dev, session)?;
        eprintln!(
            "initos: unseal policy digest ({} bytes): {}",
            digest.len(),
            crate::tpm2::hex(&digest)
        );
        crate::tpm2::unseal(&mut dev, handle, session)
    })();
    let raw = match unsealed {
        Ok(raw) => raw,
        Err(err) => {
            let _ = crate::tpm2::flush_context(&mut dev, session);
            return Err(err);
        }
    };
    let secret = strip_tpm_prefix(raw, prefix, mode)?;
    eprintln!("initos: unsealed {} {} bytes", mode, secret.len());
    Ok(secret)
}

fn strip_tpm_prefix(secret: Vec<u8>, prefix: &[u8], mode: &str) -> Result<Vec<u8>> {
    secret
        .strip_prefix(prefix)
        .map(|stripped| stripped.to_vec())
        .ok_or_else(|| format!("TPM {} secret has wrong prefix", mode).into())
}

pub(crate) fn skip_state_provision(c_exists: bool, stateless: bool, test_provision: bool) -> bool {
    !c_exists && stateless && !test_provision
}

pub(crate) fn require_state_encrypt(
    features: Option<crate::mount::StateFeatures>,
    stateless_skip: bool,
) -> std::result::Result<(), &'static str> {
    if features.is_some_and(|features| !features.encrypt) && !stateless_skip {
        return Err("STATE lacks ext4 encrypt feature; enable it offline before provisioning c");
    }
    Ok(())
}

pub(crate) fn locked_state_rescue_possible(state_mount: &str) -> bool {
    Path::new(state_mount).join("initos/c.age").exists()
}

pub(crate) fn c_is_unlocked(c_dir: &Path) -> bool {
    c_dir.join("home").is_dir()
}

fn unlock_or_recover(
    tpm: Option<Result<()>>,
    recover_fn: impl FnOnce() -> Result<()>,
) -> Result<()> {
    match tpm {
        Some(Ok(())) => Ok(()),
        result => {
            if let Some(Err(e)) = result {
                eprintln!("initos: TPM /c unlock failed: {}", e);
            }
            recover_fn()
        }
    }
}

pub(crate) fn unlock_state_c(state_mount: &str, verified_boot: bool) -> Result<()> {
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
        || crate::fscrypt::policy_identifier(c_dir.to_str().ok_or("invalid STATE path")?)?
            .is_none()
    {
        return init_c(Path::new(state_mount), verified_boot);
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
    unlock_or_recover(tpm, || unlock_c_with_password(&c_dir, &c_age, verified_boot))
}

/// TPM unlock path. PCR 7 is extended only on this successful-unseal path:
/// a failed unseal leaves PCR 7 unchanged, and the password/reseal path
/// never extends (recovery is not a TPM unseal). Testable: unseal, unlock
/// and extend are injected in unit tests, never mocked against real STATE.
fn unlock_c_with_tpm_seams(
    c_dir: &Path,
    unseal: &mut dyn FnMut() -> Result<Vec<u8>>,
    unlock: &mut dyn FnMut(&[u8]) -> Result<()>,
    extend: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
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

fn unlock_c_with_tpm(c_dir: &Path, verified_boot: bool) -> Result<()> {
    unlock_c_with_tpm_seams(
        c_dir,
        &mut || unseal_key(verified_boot),
        &mut |key| unlock_existing(c_dir, key),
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
    unlock: &mut dyn FnMut(&[u8]) -> Result<()>,
    reseal: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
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

fn boot_password_budget_from(
    test_mode: Option<&str>,
    override_secs: Option<&str>,
) -> Duration {
    // Fixture-only override (short timeouts in tests): honored exclusively
    // under the signed-cmdline INITOS_TEST_MODE, never for production boots.
    if test_mode == Some("1") {
        if let Ok(secs) = override_secs.unwrap_or("").parse::<u64>() {
            return Duration::from_secs(secs);
        }
    }
    Duration::from_secs(BOOT_PASSWORD_BUDGET_SECS)
}

fn boot_password_budget() -> Duration {
    boot_password_budget_from(
        env::var("INITOS_TEST_MODE").ok().as_deref(),
        env::var("INITOS_TEST_PASSWORD_BUDGET_SECS").ok().as_deref(),
    )
}

fn unlock_c_with_password(c_dir: &Path, c_age: &Path, verified_boot: bool) -> Result<()> {
    // One aggregate deadline: every attempt shares the same budget, so fast
    // wrong attempts can still finish before it. Reading the actual console
    // (not journal-piped stdio) keeps password entry reachable after PID 1
    // stdio changes, and the bounded read never leaks a blocked reader.
    let deadline = Instant::now() + boot_password_budget();
    let mut read = |prompt: &str| crate::cmd::read_secret_until(prompt, Some(deadline), true);
    let mut unlock = |key: &[u8]| unlock_existing(c_dir, key);
    let mut reseal = |key: &[u8]| seal_after_recovery(key, verified_boot);
    unlock_c_with_password_seams(c_dir, c_age, &mut read, &mut unlock, &mut reseal)
}

fn unlock_c_with_password_seams(
    c_dir: &Path,
    c_age: &Path,
    read: &mut dyn FnMut(&str) -> Result<String>,
    unlock: &mut dyn FnMut(&[u8]) -> Result<()>,
    reseal: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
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

pub(crate) fn decrypt_age_with_key_file(path: &Path, key_material: &[u8]) -> Result<Vec<u8>> {
    let cipher = fs::read(path)?;
    decrypt_age_with_key(&cipher, key_material)
}

fn decrypt_age_with_key(cipher: &[u8], key_material: &[u8]) -> Result<Vec<u8>> {
    use std::str::FromStr;

    let key_string = String::from_utf8_lossy(key_material).trim().to_string();
    let mut identities: Vec<Box<dyn age::Identity>> = Vec::new();

    if !key_string.is_empty() {
        identities.push(Box::new(scrypt_identity(key_string.clone())));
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
        interrupted_key(
            &pending,
            &recovery,
            &password,
            policy.is_some(),
            provisioning_password,
            || new_random_key(state),
        )?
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
    for relative in ["home/root/etc", "home/system/etc", "mnt"] {
        fs::create_dir_all(c.join(relative))?;
    }
    // Provision only fresh operator directories. Leave existing ownership alone.
    for relative in ["home/admin", "home/admin/etc", "home/admin/etc/mesh-init"] {
        use std::os::unix::fs::DirBuilderExt;
        let path = c.join(relative);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => std::os::unix::fs::chown(&path, Some(2900), Some(2900))?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists
                && path.symlink_metadata()?.is_dir() => {}
            Err(e) => return Err(e.into()),
        }
    }
    File::open(&c)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let key = interrupted_key(
            &pending,
            &recovery,
            "chosen password",
            false,
            || panic!("decryptable pending must not prompt for replacement password"),
            generate,
        )
        .unwrap();
        assert_eq!(key, b"interrupted key");
        assert_eq!(generated.get(), 0);
        assert!(recovery.is_file());
        assert!(!pending.exists());
        assert_eq!(
            recover(&recovery, "chosen password").unwrap(),
            b"interrupted key"
        );

        // Undecryptable temporary with no policy: failing password confirmation
        // preserves pending and never writes a replacement recovery file.
        let pending = dir.path().join(".c.age.pending2");
        fs::write(&pending, b"garbage from an interrupted write").unwrap();
        let recovery2 = dir.path().join("c.age2");
        assert!(interrupted_key(
            &pending,
            &recovery2,
            "typo password",
            false,
            || Err("unconfirmed".into()),
            generate,
        )
        .is_err());
        assert_eq!(generated.get(), 0);
        assert!(pending.is_file());
        assert!(!recovery2.exists());

        // Confirmed replacement replaces the corrupt temporary using the confirmed
        // password rather than the initial unconfirmed resume entry.
        let key = interrupted_key(
            &pending,
            &recovery2,
            "typo password",
            false,
            || Ok("confirmed password".to_owned()),
            generate,
        )
        .unwrap();
        assert_eq!(key, b"replacement key");
        assert_eq!(generated.get(), 1);
        assert!(!pending.exists());
        assert!(recover(&recovery2, "typo password").is_err());
        assert!(recover(&recovery2, "confirmed password").unwrap() == b"replacement key");

        // An existing policy without published ciphertext: never regenerate.
        let pending = dir.path().join(".c.age.pending3");
        fs::write(&pending, b"maybe the only recoverable key").unwrap();
        let recovery3 = dir.path().join("c.age3");
        assert!(interrupted_key(
            &pending,
            &recovery3,
            "chosen password",
            true,
            || panic!("existing policy must never confirm replacement"),
            generate,
        )
        .is_err());
        assert_eq!(generated.get(), 1);
        assert!(pending.is_file());
        assert!(!recovery3.exists());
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

    #[test]
    fn unlock_or_recover_matrix() {
        use std::cell::Cell;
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
            }
        }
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
    fn unlock_attempt_reseal_failure_after_successful_unlock_is_only_a_warning() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let c_dir = dir.path().join("c");
        fs::create_dir_all(c_dir.join("home")).unwrap();
        let c_age = dir.path().join("initos/c.age");
        fs::create_dir_all(c_age.parent().unwrap()).unwrap();
        save_recovery(&c_age, "recovery-pass", b"fscrypt-key").unwrap();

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
        let dir = tempfile::tempdir().unwrap();
        let c_age = dir.path().join("initos/c.age");
        fs::create_dir_all(c_age.parent().unwrap()).unwrap();
        save_recovery(&c_age, "recovery-pass", b"fscrypt-key").unwrap();

        let unlocked = Cell::new(false);
        let result = unlock_attempt(
            &dir.path().join("c"),
            &c_age,
            "wrong-pass",
            &mut |_| -> Result<()> {
                unlocked.set(true);
                Ok(())
            },
            &mut |_| Ok(()),
        );
        assert!(result.is_err());
        assert!(!unlocked.get());

        let result = unlock_attempt(
            &dir.path().join("c"),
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
        let dir = tempfile::tempdir().unwrap();
        let c_dir = dir.path().join("c");
        let c_age = dir.path().join("initos/c.age");

        let reads = Cell::new(0);
        let unlocks = Cell::new(0);
        let result = unlock_c_with_password_seams(
            &c_dir,
            &c_age,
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
        assert!(message.contains("budget expired"), "{message}");
        assert!(message.contains("timed out"), "{message}");
        assert_eq!(reads.get(), 1, "no retry once the budget expired");
        assert_eq!(unlocks.get(), 0);
    }

    #[test]
    fn boot_password_attempts_share_one_budget_and_may_complete_early() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let c_dir = dir.path().join("c");
        let c_age = dir.path().join("initos/c.age");

        let reads = Cell::new(0);
        let unlocks = Cell::new(0);
        let reseals = Cell::new(0);
        let started = Instant::now();
        let result = unlock_c_with_password_seams(
            &c_dir,
            &c_age,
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
                    fs::create_dir_all(c_dir.join("home")).unwrap();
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
        assert!(result.is_ok());
        assert_eq!(reads.get(), 3, "2 bad + 1 good reads, no retry after success");
        assert_eq!(unlocks.get(), 3);
        assert_eq!(reseals.get(), 1);
        assert!(started.elapsed() < boot_password_budget());
    }

    #[test]
    fn boot_password_empty_console_entries_exhaust_attempts_without_unlock() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let c_dir = dir.path().join("c");
        let c_age = dir.path().join("initos/c.age");

        let reads = Cell::new(0);
        let unlocks = Cell::new(0);
        let result = unlock_c_with_password_seams(
            &c_dir,
            &c_age,
            &mut |_prompt| {
                reads.set(reads.get() + 1);
                Ok(String::new())
            },
            &mut |_| {
                unlocks.set(unlocks.get() + 1);
                Ok(())
            },
            &mut |_| Ok(()),
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("failed to unlock"));
        assert_eq!(reads.get(), 3);
        assert_eq!(unlocks.get(), 0);
    }

    #[test]
    fn boot_password_budget_is_thirty_seconds_and_override_needs_test_mode() {
        assert_eq!(
            boot_password_budget_from(None, None),
            Duration::from_secs(30)
        );
        assert_eq!(
            boot_password_budget_from(Some("1"), Some("3")),
            Duration::from_secs(3)
        );
        assert_eq!(
            boot_password_budget_from(Some("1"), Some("notanumber")),
            Duration::from_secs(30)
        );
        assert_eq!(
            boot_password_budget_from(Some("0"), Some("1")),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn tpm_unseal_extends_pcr7_exactly_once_and_failures_never_extend() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let c_dir = dir.path().join("c");
        fs::create_dir_all(c_dir.join("home")).unwrap();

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

        let dir2 = tempfile::tempdir().unwrap();
        let unlocked = Cell::new(false);
        let extends2 = Cell::new(0);
        assert!(unlock_c_with_tpm_seams(
            &dir2.path().join("c"),
            &mut || -> Result<Vec<u8>> { Err("unseal failed".into()) },
            &mut |_| -> Result<()> {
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
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().to_str().unwrap();
        assert!(!locked_state_rescue_possible(state));
        fs::create_dir_all(dir.path().join("initos")).unwrap();
        fs::write(dir.path().join("initos/c.age"), b"ciphertext").unwrap();
        assert!(locked_state_rescue_possible(state));
    }

    #[test]
    fn seal_to_handle_flushes_transient_handles_and_respects_overwrite() {
        struct MockSealTpm {
            fail_persist: bool,
            commands: Vec<(u32, Vec<u8>)>,
            next_rsp: Vec<u8>,
        }

        impl MockSealTpm {
            fn header(tag: u16, size: u32, rc: u32) -> Vec<u8> {
                let mut rsp = vec![0u8; 10];
                rsp[0..2].copy_from_slice(&tag.to_be_bytes());
                rsp[2..6].copy_from_slice(&size.to_be_bytes());
                rsp[6..10].copy_from_slice(&rc.to_be_bytes());
                rsp
            }
        }

        impl Read for MockSealTpm {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.next_rsp.len().min(buf.len());
                buf[..n].copy_from_slice(&self.next_rsp[..n]);
                self.next_rsp.clear();
                Ok(n)
            }
        }

        impl Write for MockSealTpm {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let cc = u32::from_be_bytes(buf[6..10].try_into().unwrap());
                self.commands.push((cc, buf.to_vec()));
                self.next_rsp = match cc {
                    0x0000_0176 => {
                        let mut rsp = Self::header(0x8001, 14, 0);
                        rsp.extend_from_slice(&0x0300_0001u32.to_be_bytes());
                        rsp
                    }
                    0x0000_0189 => {
                        let mut rsp = Self::header(0x8001, 44, 0);
                        rsp.extend_from_slice(&32u16.to_be_bytes());
                        rsp.extend_from_slice(&[0xab; 32]);
                        rsp
                    }
                    0x0000_0153 => {
                        let mut rsp = Self::header(0x8002, 22, 0);
                        rsp.extend_from_slice(&8u32.to_be_bytes());
                        rsp.extend_from_slice(&2u16.to_be_bytes());
                        rsp.extend_from_slice(&[0x11, 0x22]);
                        rsp.extend_from_slice(&2u16.to_be_bytes());
                        rsp.extend_from_slice(&[0x33, 0x44]);
                        rsp
                    }
                    0x0000_0157 => {
                        let mut rsp = Self::header(0x8002, 14, 0);
                        rsp.extend_from_slice(&0x8000_0002u32.to_be_bytes());
                        rsp
                    }
                    0x0000_0120 => {
                        let obj = u32::from_be_bytes(buf[14..18].try_into().unwrap());
                        if self.fail_persist && obj == 0x8000_0002 {
                            Self::header(0x8002, 10, 0x0000_014b) // TPM_RC_NV_DEFINED
                        } else {
                            Self::header(0x8002, 10, 0)
                        }
                    }
                    _ => Self::header(0x8001, 10, 0),
                };
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        // overwrite = true evicts existing persistent handle first and flushes session + loaded.
        let mut dev = MockSealTpm {
            fail_persist: false,
            commands: Vec::new(),
            next_rsp: Vec::new(),
        };
        seal_to_handle(&mut dev, 0x8100_0000, b"key", b"secc:", 0x8100_1003, true).unwrap();
        let ccs: Vec<u32> = dev.commands.iter().map(|(cc, _)| *cc).collect();
        assert_eq!(
            ccs,
            vec![
                0x176, 0x17f, 0x189, 0x165, 0x153, 0x157, 0x120, 0x120, 0x165
            ]
        );
        // First EvictControl evicts persistent handle; second persists transient 0x8000_0002.
        assert_eq!(
            u32::from_be_bytes(dev.commands[6].1[14..18].try_into().unwrap()),
            0x8100_1003
        );
        assert_eq!(
            u32::from_be_bytes(dev.commands[7].1[14..18].try_into().unwrap()),
            0x8000_0002
        );
        // Loaded transient handle is flushed cleanly.
        assert_eq!(
            u32::from_be_bytes(dev.commands[8].1[10..14].try_into().unwrap()),
            0x8000_0002
        );

        // overwrite = false skips pre-eviction and still flushes loaded transient handle on persist error.
        let mut dev = MockSealTpm {
            fail_persist: true,
            commands: Vec::new(),
            next_rsp: Vec::new(),
        };
        assert!(seal_to_handle(&mut dev, 0x8100_0000, b"key", b"devc:", 0x8100_1002, false).is_err());
        let ccs: Vec<u32> = dev.commands.iter().map(|(cc, _)| *cc).collect();
        assert_eq!(ccs, vec![0x176, 0x17f, 0x189, 0x165, 0x153, 0x157, 0x120, 0x165]);
        assert_eq!(
            u32::from_be_bytes(dev.commands[7].1[10..14].try_into().unwrap()),
            0x8000_0002
        );
    }

    #[test]
    fn save_recovery_uses_bounded_scrypt_work_factor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.age");
        save_recovery(&path, "bounded password", b"recovery-key").unwrap();
        let raw = fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("age-encryption.org/v1"));
        let stanza = lines.next().expect("scrypt stanza line");
        assert!(stanza.starts_with("-> scrypt "), "unexpected stanza: {stanza}");
        let parts: Vec<&str> = stanza.split_whitespace().collect();
        assert_eq!(parts.len(), 4, "unexpected scrypt stanza parts: {parts:?}");
        assert_eq!(parts[3], SCRYPT_WORK_FACTOR.to_string());
        assert!(SCRYPT_WORK_FACTOR <= 18);
        assert_eq!(recover(&path, "bounded password").unwrap(), b"recovery-key");
    }
}

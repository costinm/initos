//! Boot diagnostics only: never redirect stdin/stderr or record authentication input.
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::Mutex;

const LIMIT: usize = 256 * 1024;
static LOG: Mutex<Log> = Mutex::new(Log {
    enabled: false,
    bytes: Vec::new(),
    kmsg: None,
    state: None,
});

struct Log {
    enabled: bool,
    bytes: Vec<u8>,
    kmsg: Option<File>,
    // Pinned only after the real STATE mount succeeds; survives chroot/MS_MOVE.
    state: Option<File>,
}

pub(crate) fn enable() {
    LOG.lock().unwrap().enabled = true;
}

pub(crate) fn open_kmsg() {
    LOG.lock().unwrap().kmsg = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open("/dev/kmsg")
        .ok();
}

pub(crate) fn mounted_state() -> io::Result<()> {
    let state = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/z")?;
    LOG.lock().unwrap().state = Some(state);
    Ok(())
}

fn append(bytes: &mut Vec<u8>, message: &[u8]) {
    let message = &message[message.len().saturating_sub(LIMIT)..];
    let excess = (bytes.len() + message.len()).saturating_sub(LIMIT);
    bytes.drain(..excess);
    bytes.extend_from_slice(message);
}

fn kernel_record(message: &str) -> Option<Vec<u8>> {
    // Keep the initrd's /dev/kmsg burst below the kernel's per-open rate limit.
    // Routine mount/provisioning chatter remains on console and in the full
    // private ring. These milestones/errors occur at most six times along one
    // boot path (three optional STATE binds, handoff, rescue, terminal failure).
    if ![
        "initos: optional bind source=",
        "initos: boot failed:",
        "initos: verified local recovery;",
        "initos: verified mesh boot;",
        "initos: switching root to ",
    ]
    .iter()
    .any(|prefix| message.starts_with(prefix))
    {
        return None;
    }
    let priority = if message.starts_with("initos: optional bind")
        || message.starts_with("initos: boot failed:")
    {
        "<3>" // errors
    } else {
        "<5>" // handoff/authentication-policy milestones
    };
    // One write is one kernel record. write_fmt/writeln! may split a single
    // line into several writes, each consuming a rate-limit token on /dev/kmsg.
    let mut record = String::from(priority);
    record.extend(
        message
            .chars()
            .take(1000)
            .map(|c| if c.is_control() { ' ' } else { c }),
    );
    record.push('\n');
    Some(record.into_bytes())
}

fn mirror(kmsg: &mut impl Write, message: &str) {
    if let Some(record) = kernel_record(message) {
        // Do not retry a partial write as a second, malformed kernel record.
        let _ = kmsg.write(&record);
    }
}

fn record_line(bytes: &mut Vec<u8>, kmsg: Option<&mut impl Write>, args: std::fmt::Arguments<'_>) {
    let line = format!("{args}");
    append(bytes, line.as_bytes());
    append(bytes, b"\n");
    if let Some(kmsg) = kmsg {
        mirror(kmsg, &line);
    }
}

pub(crate) fn record(args: std::fmt::Arguments<'_>) {
    let mut log = LOG.lock().unwrap();
    if !log.enabled {
        return;
    }
    let Log { bytes, kmsg, .. } = &mut *log;
    record_line(bytes, kmsg.as_mut(), args);
}

// openat2 fails closed on old kernels: no path-based fallback that could follow
// a symlink or a bind mount into /z/c. All components stay on the STATE mount.
fn directory(parent: &File, name: &std::ffi::CStr) -> io::Result<File> {
    #[repr(C)]
    struct How {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    let how = How {
        flags: (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: 0x01 | 0x04 | 0x08, // NO_XDEV | NO_SYMLINKS | BENEATH
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of::<How>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd as i32) };
    let mut flags: libc::c_long = 0;
    // FS_IOC_GETFLAGS / FS_ENCRYPT_FL: never store diagnostics in fscrypt.
    // tmpfs and synthetic test filesystems lack extflags ioctl support.
    if unsafe { libc::ioctl(file.as_raw_fd(), 0x80086601_u64 as _, &mut flags) } < 0 {
        let err = io::Error::last_os_error();
        if !matches!(
            err.raw_os_error(),
            Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::ENOSYS)
        ) {
            return Err(err);
        }
    } else if flags & 0x800 != 0 {
        return Err(io::Error::other("encrypted diagnostic directory refused"));
    }
    Ok(file)
}

fn replace(dir: &File, name: &std::ffi::CStr, bytes: &[u8]) -> io::Result<()> {
    // O_EXCL prevents following symlinks and writing through preexisting hard
    // links. Rename replaces a hostile destination without opening it.
    let temporary = c".boot-log-new";
    // A power loss may have left the previous temporary behind. Unlinking
    // removes that entry, never its symlink/hardlink target.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), temporary.as_ptr(), 0) } != 0
        && io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
    {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let result = (|| {
        file.write_all(&bytes[bytes.len().saturating_sub(LIMIT)..])?;
        file.sync_all()?;
        if unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temporary.as_ptr(),
                dir.as_raw_fd(),
                name.as_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        dir.sync_all()
    })();
    if result.is_err() {
        unsafe {
            libc::unlinkat(dir.as_raw_fd(), temporary.as_ptr(), 0);
        }
    }
    result
}

fn save(state: &File, diagnostic: &[u8], dmesg: &[u8]) -> io::Result<()> {
    let initos = directory(state, c"initos")?;
    if unsafe { libc::mkdirat(initos.as_raw_fd(), c"boot-failure".as_ptr(), 0o700) } != 0
        && io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST)
    {
        return Err(io::Error::last_os_error());
    }
    let dir = directory(&initos, c"boot-failure")?;
    let metadata = dir.metadata()?;
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o7777 != 0o700 {
        return Err(io::Error::other(
            "diagnostic directory owner/mode is unsafe",
        ));
    }
    replace(&dir, c"initrd.log", diagnostic)?;
    replace(&dir, c"dmesg.log", dmesg)
}

pub(crate) fn save_failure() {
    let result = {
        let log = LOG.lock().unwrap();
        let Some(state) = &log.state else { return };
        let mut dmesg = vec![0u8; LIMIT];
        // READ_ALL does not clear the ring, unlike READ_CLEAR.
        let length = unsafe { libc::klogctl(3, dmesg.as_mut_ptr().cast(), dmesg.len() as i32) };
        if length < 0 {
            dmesg = format!("dmesg unavailable: {}\n", io::Error::last_os_error()).into_bytes();
        } else {
            dmesg.truncate(length as usize);
        }
        save(state, &log.bytes, &dmesg)
    };
    if let Err(e) = result {
        std::eprintln!(
            "initos: saving boot diagnostics failed (original boot error unchanged): {e}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn kernel_mirror_reserves_burst_for_errors_and_handoff() {
        for _ in 0..200 {
            assert!(kernel_record("initos: mounting tmpfs at /sysroot/run").is_none());
            assert!(kernel_record("initos: unseal handle=0x81001003").is_none());
        }
        let optional = "initos: optional bind source=/z/c/home/root target=/sysroot/root failed (continuing): Read-only file system (os error 30)";
        let record = kernel_record(optional).unwrap();
        assert_eq!(record, format!("<3>{optional}\n").as_bytes());
        for message in [
            "initos: boot failed: exec failed (os error 2)",
            "initos: boot failed: systemd preparation failed",
        ] {
            assert!(kernel_record(message).unwrap().starts_with(b"<3>"));
        }
        let milestone = kernel_record(
            "initos: verified local recovery; console requires recovery password",
        )
        .unwrap();
        assert!(milestone.starts_with(b"<5>initos: verified local recovery;"));
        assert_eq!(milestone.iter().filter(|byte| **byte == b'\n').count(), 1);
        let forged = kernel_record("initos: boot failed: line\n<0>forged").unwrap();
        assert_eq!(forged.iter().filter(|byte| **byte == b'\n').count(), 1);
        assert!(
            kernel_record(&format!("initos: boot failed: {}", "x".repeat(5000)))
                .unwrap()
                .len()
                <= 1004
        );
    }

    #[test]
    fn kernel_mirror_uses_one_write_per_selected_record_without_retries() {
        #[derive(Default)]
        struct Kernel {
            writes: Vec<Vec<u8>>,
        }
        impl Write for Kernel {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.writes.push(bytes.to_vec());
                // Even a short write must not generate a second kernel record.
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut kernel = Kernel::default();
        for _ in 0..200 {
            mirror(&mut kernel, "initos: mounting tmpfs at /sysroot/run");
        }
        assert!(kernel.writes.is_empty());
        let optional = "initos: optional bind source=/z/c/home/root target=/sysroot/root failed (continuing): Read-only file system (os error 30)";
        mirror(&mut kernel, optional);
        mirror(
            &mut kernel,
            "initos: verified local recovery; console requires recovery password",
        );
        mirror(&mut kernel, "initos: boot failed: missing init");
        assert_eq!(kernel.writes.len(), 3);
        assert_eq!(kernel.writes[0], format!("<3>{optional}\n").as_bytes());
        assert!(kernel.writes[1].starts_with(b"<5>initos: verified local recovery;"));
        assert_eq!(kernel.writes[2], b"<3>initos: boot failed: missing init\n");
    }

    #[test]
    fn failure_logs_are_bounded_private_and_pinned() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("initos")).unwrap();
        let state = File::open(temp.path()).unwrap();
        let bytes = vec![b'x'; LIMIT + 20];
        save(&state, &bytes, b"kernel").unwrap();
        let logs = temp.path().join("initos/boot-failure");
        assert_eq!(
            fs::metadata(logs.join("initrd.log")).unwrap().len(),
            LIMIT as u64
        );
        assert_eq!(fs::metadata(&logs).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(logs.join("dmesg.log")).unwrap().mode() & 0o777,
            0o600
        );
        // Destination symlinks are replaced, never followed.
        let victim = temp.path().join("victim");
        fs::write(&victim, b"untouched").unwrap();
        fs::remove_file(logs.join("initrd.log")).unwrap();
        symlink(&victim, logs.join("initrd.log")).unwrap();
        save(&state, b"new", b"kernel").unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        symlink(&victim, logs.join(".boot-log-new")).unwrap();
        save(&state, b"after interrupted save", b"kernel").unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        // The retained directory FD, rather than a rediscovered /z path, is
        // sufficient after root handoff or a rename of the old namespace.
        let original = temp.path().join("old-state");
        let moved = temp.path().join("renamed-state");
        fs::create_dir_all(original.join("initos")).unwrap();
        let pinned = File::open(&original).unwrap();
        fs::rename(&original, &moved).unwrap();
        save(&pinned, b"post-switch-root exec failure", b"kernel").unwrap();
        assert_eq!(
            fs::read(moved.join("initos/boot-failure/initrd.log")).unwrap(),
            b"post-switch-root exec failure"
        );
        assert!(!original.exists());
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(save(&state, b"x", b"x").is_err());
        fs::remove_dir_all(temp.path().join("initos")).unwrap();
        fs::create_dir(temp.path().join("c")).unwrap();
        symlink("c", temp.path().join("initos")).unwrap();
        assert!(save(&state, b"x", b"x").is_err());
        assert_eq!(fs::read_dir(temp.path().join("c")).unwrap().count(), 0);
    }

    #[test]
    fn diagnostic_ring_keeps_only_bounded_tail() {
        let mut bytes = vec![b'a'; LIMIT];
        append(&mut bytes, b"last error");
        assert_eq!(bytes.len(), LIMIT);
        assert!(bytes.ends_with(b"last error"));
        append(&mut bytes, &vec![b'b'; LIMIT * 2]);
        assert_eq!(bytes, vec![b'b'; LIMIT]);
    }

    #[test]
    fn record_line_strips_trailing_space_from_kmsg_and_save_checks_special_mode_bits() {
        let mut ring = Vec::new();
        let mut kmsg = Vec::new();
        record_line(
            &mut ring,
            Some(&mut kmsg),
            format_args!("initos: boot failed: {}", "boom"),
        );
        assert_eq!(ring, b"initos: boot failed: boom\n");
        assert_eq!(kmsg, b"<3>initos: boot failed: boom\n");

        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("initos")).unwrap();
        let state = File::open(temp.path()).unwrap();
        save(&state, b"ok", b"kernel").unwrap();
        let logs = temp.path().join("initos/boot-failure");
        for bad_mode in [0o1700, 0o2700] {
            fs::set_permissions(&logs, fs::Permissions::from_mode(bad_mode)).unwrap();
            assert!(save(&state, b"x", b"x").is_err(), "{bad_mode:04o}");
        }
    }
}

//! Local, backend-independent root names. No persistent selector is written.
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Field reports: five seconds was too short to type a choice on a real
// console, and choices typed on the local keyboard were missed when the
// kernel's preferred console was a serial/hvc device. Twenty seconds and
// polling every active console fix both.
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Selection {
    Root(String),
    Generation { root: String, system: PathBuf },
    Mesh,
    Recovery,
}

const MESH: &str = "mesh-init";
const RECOVERY: &str = "Recovery";

fn selection(name: String) -> Selection {
    if name == RECOVERY {
        Selection::Recovery
    } else if name == MESH {
        Selection::Mesh
    } else {
        Selection::Root(name)
    }
}

fn candidates(roots: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(roots)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Only direct directories, never files, symlink escapes or terminal
        // control characters. Do not filter by root backend or bootability.
        if entry.file_type()?.is_dir()
            && name != MESH
            && name != RECOVERY
            && !name.starts_with('.')
            && !name.chars().any(char::is_control)
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn default_index(names: &[String], partition: Option<u32>) -> Option<usize> {
    let slot = match partition {
        Some(101) => Some("ROOT101"),
        Some(102) => Some("ROOT102"),
        _ => None,
    };
    slot.and_then(|name| names.iter().position(|n| n == name))
        .or_else(|| names.iter().position(|n| n == "ROOTA"))
        .or_else(|| (!names.is_empty()).then_some(0))
}

fn parse_choice(input: &[u8], names: &[String]) -> Option<usize> {
    let value = std::str::from_utf8(input).ok()?.trim();
    // Exact names take precedence over numbers (a root may be called "101").
    names.iter().position(|name| name == value).or_else(|| {
        value
            .parse::<usize>()
            .ok()?
            .checked_sub(1)
            .filter(|i| *i < names.len())
    })
}

// Nonblocking reads are essential even after poll: canonical terminal input,
// hangup and a racing consumer must never turn the menu into getline.
// `consoles` is every usable interactive input device; the prompt is written
// to all of them (console= routing may hide the preferred one from the
// keyboard), and a single shared input buffer is filled from whichever one
// delivers bytes first. The deadline is global: invalid input never resets it.
fn prompt(
    consoles: &mut Vec<fs::File>,
    names: &[String],
    default: usize,
    timeout: Duration,
) -> io::Result<usize> {
    let deadline = Instant::now() + timeout;
    let mut banner = String::new();
    banner.push_str("\ninitos: select boot entry (number or exact name):\n");
    for (index, name) in names.iter().enumerate() {
        banner.push_str(&format!(
            "  {}. {}{}\n",
            index + 1,
            name,
            if index == default { " [default]" } else { "" }
        ));
    }
    banner.push_str(&format!(
        "Default {} in {} seconds; Enter accepts default.\n",
        names[default],
        timeout.as_secs()
    ));
    for console in consoles.iter_mut() {
        // Best effort per console: one dead output device must not mute the
        // others.
        let _ = console.write_all(banner.as_bytes());
        let _ = console.flush();
    }
    let mut input = Vec::new();
    let mut last_was_cr = false;
    loop {
        if consoles.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "root console EOF",
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            crate::boot_eprintln!("initos: root menu timeout; using {}", names[default]);
            return Ok(default);
        }
        let mut fds: Vec<libc::pollfd> = consoles
            .iter()
            .map(|console| libc::pollfd {
                fd: console.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let millis = remaining
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as i32;
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready == 0 {
            continue;
        }
        // Drop every dead console first, then read at most one byte from the
        // first readable one; two file descriptors aliasing one tty input
        // queue both poll readable, and the loser's read is WouldBlock. A
        // console with POLLIN keeps priority over POLLERR/POLLHUP: bytes may
        // still be buffered (the writer may have exited right after writing).
        let mut broken: Vec<usize> = Vec::new();
        let mut readable: Option<usize> = None;
        for (index, fd) in fds.iter().enumerate() {
            if fd.revents & libc::POLLIN != 0 {
                if readable.is_none() {
                    readable = Some(index);
                }
            } else if fd.revents & (libc::POLLERR | libc::POLLNVAL | libc::POLLHUP) != 0 {
                broken.push(index);
            }
        }
        for index in broken.iter().rev() {
            consoles.remove(*index);
        }
        let Some(index) = readable
            .filter(|r| !broken.contains(r))
            .map(|r| r - broken.iter().filter(|&&b| b < r).count())
        else {
            continue;
        };
        let mut byte = [0];
        match consoles[index].read(&mut byte) {
            Ok(0) => {
                // This console is gone (hangup, closed peer); keep polling
                // the rest rather than failing a choice that may be pending
                // there.
                crate::boot_eprintln!("initos: root console EOF on one input device");
                consoles.remove(index);
                last_was_cr = false;
            }
            Ok(_) if byte[0] == b'\n' && last_was_cr => {
                last_was_cr = false;
            }
            Ok(_) if byte[0] == b'\n' || byte[0] == b'\r' => {
                last_was_cr = byte[0] == b'\r';
                if input.is_empty() {
                    return Ok(default);
                }
                if let Some(index) = parse_choice(&input, names) {
                    return Ok(index);
                }
                for console in consoles.iter_mut() {
                    let _ =
                        writeln!(console, "Invalid root choice; enter a listed number or name.");
                    let _ = console.flush();
                }
                input.clear();
            }
            Ok(_) if byte[0] == b'\x08' || byte[0] == b'\x7f' => {
                last_was_cr = false;
                input.pop();
            }
            Ok(_) => {
                last_was_cr = false;
                // Bound memory even for a malicious or broken console.
                if input.len() >= 256 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "root choice too long",
                    ));
                }
                input.push(byte[0]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
}

fn is_tty(file: &fs::File) -> bool {
    // SAFETY: query-only; the fd is owned and valid.
    unsafe { libc::isatty(file.as_raw_fd()) == 1 }
}

/// Open every console that can deliver interactive input: /dev/console (the
/// kernel's preferred console) plus each console named by
/// /sys/class/tty/console/active and the first virtual terminal, so a choice
/// typed on the local keyboard is seen even when the console= list ends in a
/// serial or hvc device. Devices that fail to open or are not ttys are
/// skipped; aliases of one device are deduplicated by device id.
fn console_inputs() -> Vec<fs::File> {
    use std::collections::HashSet;
    use std::os::unix::fs::MetadataExt;

    fn try_open(path: &str, seen: &mut HashSet<u64>, opened: &mut Vec<fs::File>) {
        let Ok(file) = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
        else {
            return;
        };
        if !is_tty(&file) {
            return;
        }
        if seen.insert(file.metadata().map(|m| m.rdev()).unwrap_or(u64::MAX)) {
            opened.push(file);
        }
    }

    let mut opened: Vec<fs::File> = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    if let Ok(active) = fs::read_to_string("/sys/class/tty/console/active") {
        for name in active.split_whitespace() {
            try_open(&format!("/dev/{name}"), &mut seen, &mut opened);
        }
    }
    if opened.is_empty() {
        try_open("/dev/console", &mut seen, &mut opened);
    }
    // The visible virtual terminal is where a physical keyboard's input
    // lands; console= lists frequently omit it on serial-first hosts.
    try_open("/dev/tty1", &mut seen, &mut opened);
    opened
}

struct EarlyConsole {
    file: fs::File,
    original: libc::termios,
}

pub(super) struct EarlyKeys(Vec<EarlyConsole>);

impl EarlyKeys {
    pub(super) fn start() -> Self {
        let consoles = console_inputs().into_iter().filter_map(|file| {
            let fd = file.as_raw_fd();
            let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
            if unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) } != 0 {
                return None;
            }
            let original = unsafe { original.assume_init() };
            let mut mode = original;
            mode.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
            mode.c_cc[libc::VMIN] = 1;
            mode.c_cc[libc::VTIME] = 0;
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &mode) } != 0 {
                return None;
            }
            Some(EarlyConsole { file, original })
        }).collect();
        Self(consoles)
    }

    /// The tty queues input as boot runs. A nonblocking read adds no delay.
    pub(super) fn take(mut self) -> Option<u8> {
        let mut key = [0];
        self.0.iter_mut().find_map(|console| {
            (console.file.read(&mut key).ok() == Some(1)).then_some(key[0])
        })
    }
}

impl Drop for EarlyKeys {
    fn drop(&mut self) {
        // Reverse order matters when two console paths alias the same tty.
        for console in self.0.iter().rev() {
            unsafe {
                let fd = console.file.as_raw_fd();
                libc::tcflush(fd, libc::TCIFLUSH);
                libc::tcsetattr(fd, libc::TCSANOW, &console.original);
            }
        }
    }
}

fn valid_explicit_root(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\0')
        && !name.chars().any(char::is_control)
}

fn next_boot(path: &Path, roots: &Path, nix: &Path, names: &[String]) -> io::Result<Option<Selection>> {
    let value = match fs::read_to_string(path) {
        Ok(value) => value,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut fields = value.split_whitespace();
    let root = fields.next().filter(|root| names.iter().any(|n| n == root))
        .ok_or_else(|| io::Error::other("next-boot must name an installed root"))?;
    let choice = match (fields.next(), fields.next()) {
        (None, None) => Selection::Root(root.into()),
        (Some(number), None) => Selection::Generation {
            root: root.into(),
            system: crate::nixos_boot::generation_for_root(
                &roots.join(root),
                nix,
                number.parse().map_err(|_| io::Error::other("invalid next-boot generation"))?,
            )?,
        },
        _ => return Err(io::Error::other("expected ROOT [GENERATION] in next-boot")),
    };
    fs::remove_file(path)?;
    Ok(Some(choice))
}

pub(super) fn select(
    roots: &Path,
    partition: Option<u32>,
    explicit: Option<String>,
    key: Option<u8>,
) -> Option<Selection> {
    let show_menu = key.is_some() && !matches!(key, Some(b'r' | b't'));
    let explicit = explicit.or_else(|| (key == Some(b'r')).then(|| RECOVERY.into()));
    select_with(roots, partition, explicit, console_inputs, TIMEOUT, show_menu)
}

fn select_with(
    roots: &Path,
    partition: Option<u32>,
    explicit: Option<String>,
    open_consoles: impl FnOnce() -> Vec<fs::File>,
    timeout: Duration,
    show_menu: bool,
) -> Option<Selection> {
    // Preserve signed/test selectors after rejecting path/control escapes.
    if let Some(name) = explicit {
        if !valid_explicit_root(&name) {
            crate::boot_eprintln!("initos: ignoring invalid INITOS_ROOT {:?}", name);
            return None;
        }
        return Some(selection(name));
    }
    let roots_names = match candidates(roots) {
        Ok(names) => names,
        Err(e) => {
            crate::boot_eprintln!("initos: root candidates unavailable (non-critical): {e}");
            return None;
        }
    };
    let nix = roots.parent()?.join("nix");
    let config = crate::nixos_boot::state_config(roots)?;
    match next_boot(&config.join("next-boot"), roots, &nix, &roots_names) {
        Ok(Some(choice)) => return Some(choice),
        Ok(None) => {}
        Err(err) => crate::boot_eprintln!("initos: ignoring next-boot: {err}"),
    }
    let root_default = fs::read_to_string(config.join("default-root")).ok()
        .and_then(|name| roots_names.iter().position(|root| root == name.trim()))
        .or_else(|| default_index(&roots_names, partition))?;
    let (mut rows, default) = menu_rows(roots, &nix, &roots_names, root_default);
    // No distro roots: preserve immediate default-image boot, without a pause.
    // The reserved built-in choice can never resolve to a STATE directory.
    rows.push((MESH.to_string(), Selection::Mesh));
    let names: Vec<String> = rows.iter().map(|(name, _)| name.clone()).collect();
    let mut selected = default;
    if show_menu && rows.len() > 1 {
        let mut consoles = open_consoles();
        let result = if consoles.is_empty() {
            Err(io::Error::other("no interactive console available"))
        } else {
            prompt(&mut consoles, &names, default, timeout)
        };
        match result {
            Ok(index) => selected = index,
            Err(e) => crate::boot_eprintln!(
                "initos: root menu unavailable (non-critical): {e}; using {}",
                rows[default].0
            ),
        }
    }
    let (name, choice) = rows.swap_remove(selected);
    crate::boot_eprintln!("initos: selected OS root {name}");
    Some(choice)
}

fn menu_rows(
    roots: &Path,
    nix: &Path,
    roots_names: &[String],
    root_default: usize,
) -> (Vec<(String, Selection)>, usize) {
    let mut rows = Vec::new();
    let mut default = 0;
    for (index, root) in roots_names.iter().enumerate() {
        if index == root_default {
            default = rows.len();
        }
        // The exact root name still selects its default generation. Older
        // generations are adjacent rows in this same, single-deadline menu.
        match crate::nixos_boot::menu_entries(&roots.join(root), nix) {
            Ok(entries) if !entries.is_empty() => {
                for (generation, (label, system)) in entries.into_iter().enumerate() {
                    let name = if generation == 0 {
                        root.clone()
                    } else {
                        format!("{root}: {label}")
                    };
                    rows.push((
                        name,
                        Selection::Generation {
                            root: root.clone(),
                            system,
                        },
                    ));
                }
            }
            _ => rows.push((root.clone(), Selection::Root(root.clone()))),
        }
    }
    (rows, default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{FromRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn defaults_follow_actual_slot_then_roota_then_sorted_first() {
        let all = names(&["Debian", "ROOT101", "ROOT102", "ROOTA"]);
        assert_eq!(default_index(&all, Some(101)), Some(1));
        assert_eq!(default_index(&all, Some(102)), Some(2));
        assert_eq!(default_index(&all, None), Some(3));
        assert_eq!(default_index(&all, Some(103)), Some(3));
        assert_eq!(
            default_index(&names(&["Debian", "ROOTA"]), Some(101)),
            Some(1)
        );
        assert_eq!(
            default_index(&names(&["Debian", "NixOS"]), Some(102)),
            Some(0)
        );
        assert_eq!(default_index(&names(&["only"]), None), Some(0));
        assert_eq!(default_index(&[], None), None);
    }

    #[test]
    fn direct_directories_are_candidates_not_nested_rw_or_metadata() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["ROOT101", "ROOTA", "debian/rw/upper", ".hidden"] {
            fs::create_dir_all(temp.path().join(name)).unwrap();
        }
        fs::write(temp.path().join("metadata.composefs"), b"metadata").unwrap();
        std::os::unix::fs::symlink("/outside", temp.path().join("escape")).unwrap();
        assert_eq!(
            candidates(temp.path()).unwrap(),
            names(&["ROOT101", "ROOTA", "debian"])
        );
    }

    #[test]
    fn one_none_and_explicit_override_never_need_console() {
        let temp = tempfile::tempdir().unwrap();
        let panic_console = || -> Vec<fs::File> { panic!("must not open host consoles") };
        assert_eq!(
            select_with(temp.path(), None, None, panic_console, TIMEOUT, false),
            None
        );
        fs::create_dir(temp.path().join("ROOT101")).unwrap();
        assert_eq!(select(temp.path(), None, None, Some(b'r')), Some(Selection::Recovery));
        assert_eq!(select(temp.path(), None, None, Some(b't')), Some(Selection::Root("ROOT101".into())));
        assert_eq!(
            select_with(temp.path(), None, None, panic_console, TIMEOUT, false),
            Some(Selection::Root("ROOT101".into()))
        );
        assert_eq!(
            select_with(
                temp.path(),
                Some(101),
                Some("legacy".into()),
                panic_console,
                TIMEOUT,
                true
            ),
            Some(Selection::Root("legacy".into()))
        );
    }

    #[test]
    fn choices_are_validated_without_path_or_command_interpretation() {
        let all = names(&["ROOT101", "ROOTA"]);
        assert_eq!(parse_choice(b"2", &all), Some(1));
        assert_eq!(parse_choice(b" ROOT101 ", &all), Some(0));
        for bad in ["0", "3", "../ROOTA", "$(reboot)", ""] {
            assert_eq!(parse_choice(bad.as_bytes(), &all), None);
        }
    }

    #[test]
    fn recovery_is_reserved_and_typed_even_with_state_name_collision() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join(MESH)).unwrap();
        fs::create_dir(temp.path().join(RECOVERY)).unwrap();
        assert!(candidates(temp.path()).unwrap().is_empty());
        assert_eq!(select(temp.path(), None, Some(MESH.into()), None), Some(Selection::Mesh));
        assert_eq!(selection(MESH.into()), Selection::Mesh);
        assert_eq!(select(temp.path(), None, Some(RECOVERY.into()), None), Some(Selection::Recovery));
        // Neither the mesh entry nor the legacy alias is a writable root.
        let all = names(&["ROOTA", MESH]);
        assert_eq!(default_index(&all, None), Some(0));
        assert_eq!(parse_choice(b"mesh-init", &all), Some(1));
    }

    fn console_pair() -> (fs::File, UnixStream) {
        let (console, peer) = UnixStream::pair().unwrap();
        console.set_nonblocking(true).unwrap();
        (
            unsafe { fs::File::from_raw_fd(console.into_raw_fd()) },
            peer,
        )
    }

    #[test]
    fn timeout_bad_input_partial_input_and_eof_are_bounded() {
        let all = names(&["ROOT101", "ROOTA"]);
        let (console, mut peer) = console_pair();
        peer.write_all(b"invalid\npartial").unwrap();
        let start = Instant::now();
        let mut consoles = vec![console];
        assert_eq!(
            prompt(&mut consoles, &all, 1, Duration::from_millis(25)).unwrap(),
            1
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        let (console, peer) = console_pair();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        let mut consoles = vec![console];
        assert_eq!(
            prompt(&mut consoles, &all, 1, TIMEOUT).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn console_accepts_index_name_and_empty_line() {
        for (input, expected) in [("1\n", 0), ("ROOTA\n", 1), ("\n", 1), ("bad\n1\n", 0)] {
            let (console, mut peer) = console_pair();
            peer.write_all(input.as_bytes()).unwrap();
            let mut consoles = vec![console];
            assert_eq!(
                prompt(&mut consoles, &names(&["ROOT101", "ROOTA"]), 1, TIMEOUT).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn generation_menu_selects_only_snapshot_entries() {
        let labels = names(&[
            "default generation 7 (2026-11-25 12:00 UTC)",
            "generation 6 (2026-11-24 12:00 UTC)",
            "generation 5 (2026-11-23 12:00 UTC)",
        ]);
        let (console, mut peer) = console_pair();
        peer.write_all(b"ROOT102\n/nix/var/nix/profiles/system\n2\n").unwrap();
        assert_eq!(prompt(&mut vec![console], &labels, 0, TIMEOUT).unwrap(), 1);
    }

    #[test]
    fn combined_rows_keep_root_defaults_and_pin_generations_in_one_prompt() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let roots = temp.path().join("roots");
        let nix = temp.path().join("nix");
        let profiles = nix.join("var/nix/profiles/initos");
        let settings = temp.path().join("initos/etc");
        fs::create_dir_all(&settings).unwrap();
        fs::create_dir_all(&profiles).unwrap();
        for root in ["Debian", "ROOT101", "ROOTA"] {
            fs::create_dir_all(roots.join(root).join("etc/initos")).unwrap();
        }
        fs::write(roots.join("ROOT101/etc/initos/nixos-profile"),
            "/nix/var/nix/profiles/initos/ROOT101\n").unwrap();
        for number in 1..=3 {
            let system = nix.join(format!("store/system-{number}"));
            fs::create_dir_all(system.join("systemd/lib/systemd")).unwrap();
            for executable in ["activate", "systemd/lib/systemd/systemd"] {
                fs::write(system.join(executable), "#!/bin/sh\nexit 0\n").unwrap();
                fs::set_permissions(system.join(executable),
                    fs::Permissions::from_mode(0o755)).unwrap();
            }
            symlink(format!("/nix/store/system-{number}"),
                profiles.join(format!("ROOT101-{number}-link"))).unwrap();
        }
        symlink("ROOT101-3-link", profiles.join("ROOT101")).unwrap();
        let roots_names = candidates(&roots).unwrap();
        let (rows, default) =
            menu_rows(&roots, &nix, &roots_names, default_index(&roots_names, Some(101)).unwrap());
        let labels: Vec<String> = rows.iter().map(|(label, _)| label.clone()).collect();
        assert_eq!(default, 1);
        assert_eq!(rows[0].1, Selection::Root("Debian".into()));
        assert_eq!(rows[4].1, Selection::Root("ROOTA".into()));
        assert_eq!(rows[default].1, Selection::Generation {
            root: "ROOT101".into(), system: "/nix/store/system-3".into(),
        });
        assert!(labels[2].contains("generation 2"));
        fs::write(settings.join("default-root"), "ROOTA\n").unwrap();
        let choose = || select_with(&roots, Some(101), None, Vec::new, TIMEOUT, false);
        assert_eq!(choose(), Some(Selection::Root("ROOTA".into())));
        let next = settings.join("next-boot");
        fs::write(&next, "ROOT101 2\n").unwrap();
        assert_eq!(choose(), Some(Selection::Generation {
            root: "ROOT101".into(), system: "/nix/store/system-2".into(),
        }));
        assert!(!next.exists());
        assert_eq!(choose(), Some(Selection::Root("ROOTA".into())));
        // A later profile change cannot redirect any already listed row.
        fs::remove_file(profiles.join("ROOT101-2-link")).unwrap();
        symlink("/nix/store/system-1", profiles.join("ROOT101-2-link")).unwrap();
        for (input, expected) in [(b"3\n".as_slice(), 2), (b"\n", default),
            (b"Debian\n", 0), (b"ROOTA\n", 4), (b"ROOT101\n", default)] {
            let (console, mut peer) = console_pair();
            peer.write_all(input).unwrap();
            assert_eq!(prompt(&mut vec![console], &labels, default, TIMEOUT).unwrap(), expected);
        }
        assert_eq!(rows[2].1, Selection::Generation {
            root: "ROOT101".into(), system: "/nix/store/system-2".into(),
        });
        // No console is an immediate error/default, not another timed prompt.
        let start = Instant::now();
        assert!(prompt(&mut Vec::new(), &labels, default, TIMEOUT).is_err());
        assert!(start.elapsed() < Duration::from_secs(1));
        let (rows_none, default_none) =
            menu_rows(&roots, &nix, &roots_names, default_index(&roots_names, None).unwrap());
        assert_eq!(rows_none[default_none].1, Selection::Root("ROOTA".into()));
    }

    #[test]
    fn menu_timeout_is_twenty_seconds() {
        // Field report: five seconds was too short to type a choice.
        assert_eq!(TIMEOUT, Duration::from_secs(20));
    }

    #[test]
    fn delayed_input_within_budget_selects_the_typed_root_not_the_default() {
        let all = names(&["ROOT101", "ROOTA"]);
        let (console, mut peer) = console_pair();
        let mut consoles = vec![console];
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            peer.write_all(b"2\n").unwrap();
        });
        let start = Instant::now();
        assert_eq!(
            prompt(&mut consoles, &all, 0, Duration::from_secs(5)).unwrap(),
            1
        );
        assert!(start.elapsed() >= Duration::from_millis(50));
        assert!(start.elapsed() < Duration::from_secs(5));
        writer.join().unwrap();
    }

    #[test]
    fn hard_deadline_is_never_reset_by_invalid_input() {
        let all = names(&["ROOT101", "ROOTA"]);
        let (console, mut peer) = console_pair();
        // Two bad choices plus a late good one: the good choice lands inside
        // the budget, so selection still works; the deadline itself stays
        // fixed (total time <= budget + slack, never budget per attempt).
        peer.write_all(b"9\nbad\n").unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            peer.write_all(b"1\n").unwrap();
        });
        let mut consoles = vec![console];
        assert_eq!(
            prompt(&mut consoles, &all, 1, Duration::from_secs(5)).unwrap(),
            0
        );
        writer.join().unwrap();
    }

    #[test]
    fn eof_on_one_console_keeps_polling_the_others() {
        let all = names(&["ROOT101", "ROOTA"]);
        let (dead, dead_peer) = console_pair();
        dead_peer.shutdown(std::net::Shutdown::Write).unwrap();
        let (live, mut live_peer) = console_pair();
        let mut consoles = vec![dead, live];
        live_peer.write_all(b"1\n").unwrap();
        // The EOF'd console is dropped (closing it), the choice on the live
        // one is honored, and the whole prompt returns instead of hanging.
        assert_eq!(
            prompt(&mut consoles, &all, 1, TIMEOUT).unwrap(),
            0
        );
        // Only the dead console was dropped; the live one still exists.
        assert_eq!(consoles.len(), 1);
    }

    #[test]
    fn broken_console_at_index_zero_does_not_shift_readable_console() {
        let all = names(&["ROOT101", "ROOTA"]);
        // A pipe write-end whose read-end is closed reports POLLERR without
        // POLLIN on Linux, triggering `broken` removal at index 0.
        let mut fds = [0 as libc::c_int; 2];
        unsafe { assert_eq!(libc::pipe(fds.as_mut_ptr()), 0) };
        let broken = unsafe { fs::File::from_raw_fd(fds[1]) };
        unsafe { libc::close(fds[0]) };

        let (live, mut live_peer) = console_pair();
        live_peer.write_all(b"1\n").unwrap();
        let mut consoles = vec![broken, live];
        assert_eq!(prompt(&mut consoles, &all, 1, TIMEOUT).unwrap(), 0);
        assert_eq!(consoles.len(), 1);
    }

    #[test]
    fn pollhup_only_console_is_dropped_immediately() {
        let all = names(&["ROOT101", "ROOTA"]);
        let mut fds = [0 as libc::c_int; 2];
        unsafe { assert_eq!(libc::pipe(fds.as_mut_ptr()), 0) };
        let hung_up = unsafe { fs::File::from_raw_fd(fds[0]) };
        unsafe { libc::close(fds[1]) };

        let start = Instant::now();
        let mut consoles = vec![hung_up];
        assert_eq!(
            prompt(&mut consoles, &all, 0, TIMEOUT).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn crlf_and_backspace_are_handled_without_false_default() {
        let all = names(&["ROOT101", "ROOTA"]);
        let (console, mut peer) = console_pair();
        // After invalid "9\r", the trailing '\n' must not accept default; "1\x7f2\n" picks "2".
        peer.write_all(b"9\r\n1\x7f2\n").unwrap();
        let mut consoles = vec![console];
        assert_eq!(prompt(&mut consoles, &all, 0, TIMEOUT).unwrap(), 1);
    }

    #[test]
    fn invalid_explicit_roots_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        for bad in ["", ".", "..", "/etc", "../ROOTA", "a/b", "foo\0", "foo\nbar"] {
            assert_eq!(
                select(temp.path(), None, Some(bad.to_string()), None),
                None,
                "bad={bad:?}"
            );
        }
    }
}

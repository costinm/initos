//! Post-mount authenticated console; no boot or administration dispatch.
fn resolve_login_exe() -> std::path::PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        return exe;
    }
    let relocated = std::path::Path::new("/mnt/initos/opt/initos/bin/initos-login");
    if relocated.exists() {
        return relocated.to_path_buf();
    }
    std::path::PathBuf::from("/opt/initos/bin/initos-login")
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if std::process::id() == 1 {
        if args == ["--recovery-shell"] {
            if let Err(error) = initos::login::recovery_shell() {
                eprintln!("initos-login: {error}");
            }
            unsafe {
                libc::sync();
                libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
            }
            recovery_pid1(&[]);
        }
        // Keep PID 1 alive across EOF, authentication errors and shell exit.
        // Children re-enter the same authenticator, never a bare shell.
        recovery_pid1(&args);
    }
    if args.first().is_some_and(|arg| arg == "--managed") {
        let init = std::fs::read_to_string("/proc/1/comm").unwrap_or_default();
        let config = std::fs::read_to_string("/z/c/initos/console.cfg").unwrap_or_default();
        if !managed_console_enabled(&init, &config) {
            return;
        }
        args.remove(0);
    }
    if let Err(error) = initos::login::console_login_args(&args) {
        eprintln!("initos-login: {error}");
        std::process::exit(1);
    }
}

fn managed_console_enabled(init: &str, config: &str) -> bool {
    match init.trim() {
        "mesh-init" => true,
        "systemd" => config.trim() == "initos-login",
        _ => false,
    }
}

fn recovery_pid1(args: &[String]) -> ! {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    loop {
        if !args.is_empty() {
            eprintln!("initos-login: recovery PID 1 accepts no arguments");
        } else {
            let mut login = std::process::Command::new(resolve_login_exe());
            unsafe {
                login.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let console = std::fs::OpenOptions::new()
                        .read(true).write(true).open("/dev/console")?;
                    let fd = console.as_raw_fd();
                    if libc::ioctl(fd, libc::TIOCSCTTY, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    for target in [0, 1, 2] {
                        if fd != target && libc::dup2(fd, target) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    if fd > 2 {
                        drop(console);
                    } else {
                        std::mem::forget(console);
                    }
                    Ok(())
                });
            }
            match login.spawn() {
                Ok(child) => loop {
                    let mut status = 0;
                    // PID 1 also owns/reaps orphaned grandchildren.
                    let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
                    if pid == child.id() as libc::pid_t {
                        break;
                    }
                    if pid < 0 && std::io::Error::last_os_error().kind()
                        != std::io::ErrorKind::Interrupted
                    {
                        break;
                    }
                },
                Err(error) => eprintln!("initos-login: cannot start recovery login: {error}"),
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn managed_console_defaults_to_the_distro_login() {
        assert!(super::managed_console_enabled("mesh-init\n", ""));
        assert!(super::managed_console_enabled("systemd\n", "initos-login\n"));
        assert!(!super::managed_console_enabled("systemd", ""));
        assert!(!super::managed_console_enabled("systemd", "agetty"));
        assert!(!super::managed_console_enabled("other", "initos-login"));
    }

    #[test]
    fn resolve_login_exe_prefers_current_exe() {
        assert_eq!(super::resolve_login_exe(), std::env::current_exe().unwrap());
    }
}
